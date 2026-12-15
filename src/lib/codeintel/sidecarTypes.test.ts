import { describe, expect, it } from "vitest";
import {
  parseCloneReport,
  parseDeadClusters,
  parseDeadEvidence,
  parseDiagnosticsPayload,
  parseExcludedPopulation,
  parseGraphHealthPayload,
  parseSidecarDiagnostics,
  parseSidecarGraphHealth,
} from "./types";

describe("devmap sidecar defensive parsers", () => {
  it("parses dead evidence fields and handles missing/malformed values safely", () => {
    expect(
      parseDeadEvidence({
        sites: 3,
        first_path: "src/legacy.ts",
        first_line: 42,
        first_byte: 1024,
      }),
    ).toEqual({
      sites: 3,
      first_path: "src/legacy.ts",
      first_line: 42,
      first_byte: 1024,
    });
    expect(parseDeadEvidence({ sites: -5, first_path: "   " })).toEqual({
      sites: 0,
      first_path: null,
      first_line: null,
      first_byte: null,
    });
    expect(parseDeadEvidence(null)).toBeNull();
    expect(parseDeadEvidence("not-an-object")).toBeNull();
  });

  it("parses dead clusters, excluded populations, and clone groups defensively", () => {
    const clusters = parseDeadClusters([
      {
        cluster_id: 7,
        size: 3,
        confidence: 0.92,
        members: ["src/a.ts::foo", "src/a.ts::bar"],
        reason: "isolated SCC",
      },
    ]);
    expect(clusters).toHaveLength(1);
    expect(clusters[0].cluster_id).toBe(7);
    expect(clusters[0].size).toBe(3);
    expect(clusters[0].reason).toBe("isolated SCC");

    const excluded = parseExcludedPopulation({
      not_examined: 42,
      exempt: 5,
      languages: [{ language: "python", not_examined: 42, exempt: 5, by_reason: { entry_point: 5 } }],
    });
    expect(excluded?.not_examined).toBe(42);
    expect(excluded?.exempt).toBe(5);
    expect(excluded?.languages).toHaveLength(1);
    expect(excluded?.languages[0].language).toBe("python");

    const clones = parseCloneReport({
      signed_symbols: 120,
      unsigned_symbols: 4,
      groups: {
        total: 2,
        shown: 1,
        truncated: true,
        items: [
          {
            kind: "structural",
            signature: "sig-1",
            similarity: 0.94,
            min_nodes: 18,
            is_block: false,
            members: [
              { file_path: "src/a.ts", symbol_name: "parseA", span_start: 10, span_end: 25 },
              { file_path: "src/b.ts", symbol_name: "parseB", span_start: 30, span_end: 45 },
            ],
            members_omitted: 0,
          },
        ],
      },
    });
    expect(clones?.total).toBe(2);
    expect(clones?.truncated).toBe(true);
    expect(clones?.signed_symbols).toBe(120);
    expect(clones?.groups[0].kind).toBe("structural");
    expect(clones?.groups[0].members).toHaveLength(2);
  });

  it("parses graph health payloads across upstream intel and diagnostics shapes", () => {
    const parsed = parseGraphHealthPayload({
      god_nodes: [
        {
          id: "src/core.ts",
          path: "src/core.ts",
          name: "core.ts",
          degree: 35,
          fan_in: 24,
          fan_out: 11,
        },
      ],
      circular_imports: [
        {
          nodes: ["src/a.ts", "src/b.ts", "src/a.ts"],
          length: 2,
        },
      ],
      hotspots: [
        {
          path: "src/hot.ts",
          churn: 48,
          fan_in: 19,
          call_fan_in: 12,
          score: 912,
        },
      ],
      hotspots_computed: true,
      hotspots_churn_truncated: true,
    });
    expect(parsed.god_nodes).toHaveLength(1);
    expect(parsed.god_nodes[0].fan_in).toBe(24);
    expect(parsed.god_nodes_computed).toBe(true);
    expect(parsed.circular_imports).toHaveLength(1);
    expect(parsed.circular_imports[0].nodes).toEqual(["src/a.ts", "src/b.ts", "src/a.ts"]);
    expect(parsed.hotspots).toHaveLength(1);
    expect(parsed.hotspots_churn_truncated).toBe(true);
  });

  it("parses diagnostics payloads with nested graph_intel, dead_clusters, excluded, clones, and provenance", () => {
    const diag = parseDiagnosticsPayload({
      schema_version: 4,
      generation_id: 17,
      scoped_paths: ["src/"],
      dead: {
        items: [
          {
            symbol_name: "oldHelper",
            file_path: "src/unused.ts",
            confidence: 0.95,
            is_exempt: false,
            evidence: { sites: 0, first_path: null, first_line: null, first_byte: null },
          },
        ],
        total: 1,
        truncated: false,
        dead_clusters: [{ cluster_id: 1, members: ["src/unused.ts::unusedFn"], size: 1, confidence: 0.9, reason: "isolated" }],
        excluded: { not_examined: 5, exempt: 2, languages: [{ language: "sql", not_examined: 5, exempt: 0, by_reason: {} }] },
      },
      clones: {
        groups: [{ kind: "exact", members: [{ file_path: "src/x.ts", symbol_name: "x" }, { file_path: "src/y.ts", symbol_name: "y" }] }],
      },
      graph_intel: {
        god_nodes: [{ path: "src/hub.ts", fan_in: 15, fan_out: 4, degree: 19 }],
        circular_imports: [{ nodes: ["src/m.ts", "src/n.ts"], length: 2 }],
        hotspots: [],
        hotspots_computed: false,
        hotspots_unavailable_reason: "shallow clone",
      },
    });
    expect(diag.schema_version).toBe(4);
    expect(diag.generation_id).toBe(17);
    expect(diag.scoped_paths).toEqual(["src/"]);
    expect(diag.dead_symbols).toHaveLength(1);
    expect(diag.dead_clusters).toHaveLength(1);
    expect(diag.dead_clusters_computed).toBe(true);
    expect(diag.excluded?.not_examined).toBe(5);
    expect(diag.clones?.groups).toHaveLength(1);
    expect(diag.graph_health.god_nodes[0].path).toBe("src/hub.ts");
    expect(diag.graph_health.circular_imports[0].nodes).toEqual(["src/m.ts", "src/n.ts"]);
    expect(diag.graph_health.hotspots_unavailable_reason).toBe("shallow clone");
  });

  it("preserves explicit available: false envelopes without fabricating zero findings", () => {
    const missing = parseSidecarDiagnostics({
      available: false,
      reason: "devmap CLI is not installed on PATH",
      binary: null,
      lookup: "path",
      cancelled: false,
      payload: null,
    });
    expect(missing.available).toBe(false);
    expect(missing.payload).toBeNull();
    expect(missing.reason).toContain("not installed");

    const incompatible = parseSidecarGraphHealth({
      available: false,
      reason: "devmap CLI does not support `intel` (upgrade devmap)",
      binary: "/usr/local/bin/devmap",
      lookup: "path",
      cancelled: false,
      payload: null,
    });
    expect(incompatible.available).toBe(false);
    expect(incompatible.payload).toBeNull();
    expect(incompatible.reason).toContain("upgrade devmap");
  });

  it("rejects malformed available: true envelopes with missing payload objects", () => {
    const bad = parseSidecarDiagnostics({
      available: true,
      payload: null,
    });
    expect(bad.available).toBe(false);
    expect(bad.payload).toBeNull();
  });
});
