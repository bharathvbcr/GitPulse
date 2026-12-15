import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import StructuralHealthPanels from "./StructuralHealthPanels.svelte";
import type { DiagnosticsReport, SidecarResult } from "../codeintel/types";

describe("StructuralHealthPanels", () => {
  it("renders MissingToolNotice and explicit unavailable notice when sidecar reports available: false", () => {
    const unavailable: SidecarResult<DiagnosticsReport> = {
      available: false,
      reason: "devmap binary not found on PATH",
      binary: null,
      lookup: "path",
      cancelled: false,
      payload: null,
    };
    const { body } = render(StructuralHealthPanels, {
      props: {
        repoPath: "/tmp/repo",
        diagnostics: unavailable,
      },
    });
    expect(body).toContain("structural-health-unavailable");
    expect(body).toContain("devmap binary not found on PATH");
    expect(body).toContain("not an all-clear");
    expect(body).not.toContain("No god nodes reported");
  });

  it("renders god nodes, circular imports, hotspots, dead clusters, and provenance metadata", () => {
    const diagnostics: SidecarResult<DiagnosticsReport> = {
      available: true,
      reason: null,
      binary: "/usr/local/bin/devmap",
      lookup: "path",
      cancelled: false,
      payload: {
        schema_version: 4,
        generation_id: 9,
        scoped_paths: [],
        dead_symbols: [],
        dead_symbols_total: 0,
        dead_symbols_truncated: false,
        dead_symbols_incomplete: null,
        dead_clusters: [
          {
            cluster_id: 1,
            size: 2,
            confidence: 0.9,
            members: ["src/legacy.ts::oldFn", "src/legacy.ts::oldHelper"],
            reason: "isolated subgraph",
          },
        ],
        dead_clusters_computed: true,
        dead_clusters_truncated: 0,
        dead_clusters_incomplete: null,
        excluded: {
          not_examined: 3,
          exempt: 1,
          languages: [{ language: "sql", not_examined: 3, exempt: 0, by_reason: {} }],
        },
        clones: {
          groups: [
            {
              kind: "near",
              signature: "sig-1",
              similarity: 0.91,
              is_block: false,
              members: [
                { file_path: "src/a.ts", symbol_name: "fnA" },
                { file_path: "src/b.ts", symbol_name: "fnB" },
              ],
              members_omitted: 0,
            },
          ],
          total: 1,
          shown: 1,
          truncated: false,
          signed_symbols: 40,
          unsigned_symbols: 2,
          walk_incomplete: null,
        },
        graph_health: {
          god_nodes: [
            {
              id: "src/hub.ts",
              path: "src/hub.ts",
              name: "hub.ts",
              degree: 31,
              fan_in: 22,
              fan_out: 9,
              body_nodes: null,
              byte_span: null,
            },
          ],
          god_nodes_computed: true,
          god_nodes_total: 1,
          god_nodes_truncated: false,
          circular_imports: [
            {
              nodes: ["src/alpha.ts", "src/beta.ts"],
              length: 2,
            },
          ],
          circular_imports_computed: true,
          circular_imports_total: 1,
          circular_imports_truncated: false,
          hotspots: [
            {
              path: "src/hot.ts",
              churn: 34,
              fan_in: 14,
              call_fan_in: 9,
              symbol_count: 6,
              total_body_nodes: null,
              total_symbol_bytes: null,
              score: 476,
            },
          ],
          hotspots_computed: true,
          hotspots_unavailable_reason: null,
          hotspots_total: 1,
          hotspots_truncated: false,
          hotspots_churn_truncated: true,
          incomplete_reason: null,
        },
      },
    };
    const { body } = render(StructuralHealthPanels, {
      props: {
        repoPath: "/tmp/repo",
        diagnostics,
        onFocusNode: () => {},
      },
    });
    expect(body).toContain("God nodes");
    expect(body).toContain("hub.ts");
    expect(body).toContain("Circular imports");
    expect(body).toContain("src/alpha.ts");
    expect(body).toContain("Hotspots");
    expect(body).toContain("src/hot.ts");
    expect(body).toContain("Dead clusters");
    expect(body).toContain("src/legacy.ts::oldFn");
    expect(body).toContain("isolated subgraph");
    expect(body).toContain("Focus");
    expect(body).toContain("churn capped");
  });
});
