// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  getCodeintelStatus,
  searchSymbols,
  symbolsForFile,
  getImpactAtRung,
  getImpactLayeredMany,
  getDeadSymbols,
  getNeighbors,
  cancelCodeintelQuery,
  newCodeintelCancelToken,
  buildDevmap,
  refreshDevmap,
  maybeRefreshDevmap,
  getDevmapCliStatus,
  getDevmapRepoMap,
  previewDevmapEdits,
  getCodeGraphViz,
  getMapPreviewViz,
  syncWorkspaceTabs,
  searchWorkspaceSymbols,
  listWorkspaceRepos,
  getWorkspaceLinkCandidates,
  getSuspects,
  previewDevmapIntegration,
  surveyDevmapIntegration,
  applyDevmapIntegration,
} from "./client";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

const sourceFreshness = { fresh: true as const, generation_id: 1 };

describe("codeintel client", () => {
  it("queries codeintel status", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      available: true,
      db_path: "/repo/.devcouncil/codeintel/devmap.sqlite",
      generation_id: 1,
      total_files: 42,
      total_symbols: 200,
      total_edges: 500,
      reason: null,
    });

    const status = await getCodeintelStatus("/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_status", { repoPath: "/repo" });
    expect(status.available).toBe(true);
    expect(status.generation_id).toBe(1);
  });

  it("searches symbols with budget", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      source_freshness: sourceFreshness,
      available: true,
      reason: null,
      items: [
        {
          symbol_name: "testFn",
          file_path: "src/test.rs",
          kind: "function",
          span_start_line: 10,
          span_end_line: 20,
          source_span: "fn testFn() {}",
          score: 1.0,
        },
      ],
      total: 1,
      shown: 1,
      truncated: false,
    });

    const res = await searchSymbols("/repo", "testFn", 500);
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_search", {
      repoPath: "/repo",
      query: "testFn",
      tokenBudget: 500,
    });
    expect(res.items).toHaveLength(1);
    expect(res.items[0].symbol_name).toBe("testFn");
  });

  it("loads symbols for one file at a named head", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      available: true,
      reason: null,
      file_path: "src/lib.rs",
      requested_head_sha: "abc",
      generation_id: 1,
      generation_head_sha: "abc",
      head_matches: true,
      items: [
        {
          symbol_name: "main",
          qualified_name: "main",
          kind: "Function",
          span_start_line: 1,
          span_end_line: 10,
        },
      ],
      total: 1,
      shown: 1,
      truncated: false,
    });

    const res = await symbolsForFile("/repo", "src/lib.rs", "abc");
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_symbols_for_file", {
      repoPath: "/repo",
      filePath: "src/lib.rs",
      headSha: "abc",
    });
    expect(res.head_matches).toBe(true);
    expect(res.items[0].symbol_name).toBe("main");
  });

  it("queries dead symbols", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      source_freshness: sourceFreshness,
      available: true,
      reason: null,
      items: [
        {
          symbol_name: "unused_helper",
          file_path: "src/legacy.rs",
          confidence: 0.9,
          is_exempt: false,
          exemption_reason: null,
        },
      ],
      total: 1,
      shown: 1,
      truncated: false,
    });

    const res = await getDeadSymbols("/repo", 1000);
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_dead_symbols", {
      repoPath: "/repo",
      tokenBudget: 1000,
    });
    expect(res.items[0].symbol_name).toBe("unused_helper");
  });

  it("queries impact at rung and layered impact for many targets", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      source_freshness: sourceFreshness,
      available: true,
      reason: null,
      items: [],
      total: 2,
      shown: 0,
      truncated: false,
      rungs: { deterministic: 1, high: 1, speculative: 0, filtered_out: 3 },
    });
    const atRung = await getImpactAtRung("/repo", "src/a.ts", 20, "high");
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_impact_at_rung", {
      repoPath: "/repo",
      target: "src/a.ts",
      tokenBudget: 20,
      minRung: "high",
    });
    expect(atRung.rungs?.filtered_out).toBe(3);

    vi.mocked(invoke).mockResolvedValueOnce([]);
    await getImpactLayeredMany("/repo", ["a.ts", "b.ts"], 800);
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_impact_layered_many", {
      repoPath: "/repo",
      targets: ["a.ts", "b.ts"],
      tokenBudget: 800,
    });
  });

  it("batches preview edits", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      available: true,
      files: [],
      cancelled: false,
    });
    await previewDevmapEdits("/repo", [["src/a.ts", "console.log(1)"]]);
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_preview_many", {
      repoPath: "/repo",
      files: [["src/a.ts", "console.log(1)"]],
    });
  });

  it("names the preview batch so it can be cancelled", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ available: true, files: [], cancelled: false });
    await previewDevmapEdits("/repo", [["src/a.ts", "x"]], "tok-1");
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_preview_many", {
      repoPath: "/repo",
      files: [["src/a.ts", "x"]],
      cancelToken: "tok-1",
    });
  });

  it("loads ranked code-graph and map-preview canvas payloads", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      available: true,
      kind: "code_graph",
      payload: {
        nodes: [],
        links: [],
        counts: { nodes_shown: 0, nodes_total: 0, nodes_truncated: false },
      },
    });
    await getCodeGraphViz("/repo", true, 500);
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_viz", {
      repoPath: "/repo",
      symbols: true,
      maxNodes: 500,
    });

    vi.mocked(invoke).mockResolvedValueOnce({
      available: true,
      kind: "map_preview",
      payload: { nodes: [], links: [] },
    });
    await getMapPreviewViz("/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_map_preview", { repoPath: "/repo" });
  });

  it("syncs and searches the multi-repo workspace registry", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      version: 1,
      registry_root: "/a",
      registry_path: "/a/.devmap/workspace.json",
      repos: [{ name: "a", root: "/a", db: ".devmap/codeintel/devmap.sqlite", db_path: "/a/.devmap/codeintel/devmap.sqlite" }],
      skipped_untrusted: [], skipped_unavailable: [],
    });
    await syncWorkspaceTabs("/a", ["/a", "/b"]);
    expect(invoke).toHaveBeenCalledWith("cmd_workspace_sync", {
      registryRoot: "/a",
      repoPaths: ["/a", "/b"],
    });

    vi.mocked(invoke).mockResolvedValueOnce({
      items: [],
      repos_queried: 0,
      unavailable: [],
      total: 0,
      shown: 0,
      hidden: 0,
      truncated: false,
      semantic: true,
    });
    await searchWorkspaceSymbols("/a", "Widget", 400, true);
    expect(invoke).toHaveBeenCalledWith("cmd_workspace_search", {
      registryRoot: "/a",
      query: "Widget",
      tokenBudget: 400,
      semantic: true,
    });

    vi.mocked(invoke).mockResolvedValueOnce({ version: 1, registry_root: "/a", registry_path: "/a/.devmap/workspace.json", repos: [], skipped_untrusted: [], skipped_unavailable: [] });
    await listWorkspaceRepos("/a");
    expect(invoke).toHaveBeenCalledWith("cmd_workspace_list", { registryRoot: "/a" });

    vi.mocked(invoke).mockResolvedValueOnce({ links: [], coverage_gaps: [], count: 0, repos_considered: 1 });
    await getWorkspaceLinkCandidates("/a");
    expect(invoke).toHaveBeenCalledWith("cmd_workspace_link_candidates", {
      registryRoot: "/a",
    });
  });

  it("covers the remaining codeintel and digmap IPC wrappers", async () => {
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "cmd_codeintel_neighbors") return [];
      if (command === "cmd_codeintel_cancel") return true;
      return {};
    });

    await getNeighbors("/repo", ["src/a.ts"], 30);
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_neighbors", {
      repoPath: "/repo",
      targets: ["src/a.ts"],
      tokenBudget: 30,
      minRung: undefined,
    });

    const token = newCodeintelCancelToken();
    expect(token.length).toBeGreaterThan(4);
    await cancelCodeintelQuery(token);
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_cancel", { cancelToken: token });

    await buildDevmap("/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_build", { repoPath: "/repo" });
    await refreshDevmap("/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_refresh", { repoPath: "/repo" });
    await maybeRefreshDevmap("/repo", true);
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_maybe_refresh", {
      repoPath: "/repo",
      repoChanged: true,
    });
    await getDevmapCliStatus("/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_status", { repoPath: "/repo" });
    await getDevmapRepoMap("/repo");
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_repo_map", { repoPath: "/repo" });
  });

  it("rejects a null dead-symbol payload instead of returning it to Health", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(null);
    await expect(getDeadSymbols("/repo")).rejects.toThrow(/no payload/);
  });

  it("rejects an available dead-symbol payload that omitted items", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ available: true, truncated: false });
    await expect(getDeadSymbols("/repo")).rejects.toThrow(/without items/);
  });

  it("rejects a null status payload instead of returning it to Health", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(null);
    await expect(getCodeintelStatus("/repo")).rejects.toThrow(/no payload/);
  });

  it("keeps an unavailable dead-symbol query as unavailable, not a crash", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({
      source_freshness: { fresh: null, reason: "index missing" },
      available: false,
      reason: "index missing",
    });
    const res = await getDeadSymbols("/repo");
    expect(res.available).toBe(false);
    expect(res.items).toEqual([]);
    expect(res.reason).toBe("index missing");
  });
});

describe("suspects and agent-host integration commands", () => {
  const plan = { available: true, host: "claude", entries: [], applied: false };

  it("asks for suspects in the window and parses the answer", async () => {
    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockResolvedValueOnce({
      response: { source_freshness: sourceFreshness, available: true, reason: null, items: [], total: 0, shown: 0, truncated: false },
      scope: { indexed_head: "abc", since: "v1", cone_size: 2.9, blamed_symbols: -4, resolved_targets: ["parse", 7], refusals: ["too big", 3] },
    });
    const answer = await getSuspects("/repo", "panic in parse", "v1", 3);
    expect(invoke).toHaveBeenCalledWith("cmd_codeintel_suspects", { repoPath: "/repo", symptom: "panic in parse", since: "v1", depth: 3 });
    expect(answer.scope).toEqual({ indexed_head: "abc", since: "v1", cone_size: 2, blamed_symbols: 0, refusals: ["too big"], resolved_targets: ["parse"] });
  });

  it.each([
    ["cmd_devmap_integration_preview", previewDevmapIntegration],
    ["cmd_devmap_integration_apply", applyDevmapIntegration],
  ] as const)("%s names the repository and host and rejects an unreadable plan", async (command, call) => {
    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockResolvedValueOnce(plan);
    await expect(call("/repo", "claude" as never)).resolves.toMatchObject({ host: "claude", available: true });
    expect(invoke).toHaveBeenCalledWith(command, { repoPath: "/repo", host: "claude" });
    vi.mocked(invoke).mockResolvedValueOnce({ available: true });
    await expect(call("/repo", "claude" as never)).rejects.toThrow(`${command} returned no host`);
  });

  it("surveys every host and refuses a reply that is not a list", async () => {
    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockResolvedValueOnce([plan, { ...plan, host: "codex" }]);
    const plans = await surveyDevmapIntegration("/repo");
    expect(plans.map((p) => p.host)).toEqual(["claude", "codex"]);
    expect(invoke).toHaveBeenCalledWith("cmd_devmap_integration_survey", { repoPath: "/repo" });
    vi.mocked(invoke).mockResolvedValueOnce(plan);
    await expect(surveyDevmapIntegration("/repo")).rejects.toThrow("returned no plan list");
  });
});
