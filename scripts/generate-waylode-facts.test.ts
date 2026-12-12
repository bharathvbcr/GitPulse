import { describe, expect, it } from "vitest";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  REPO_ROOT,
  generateWaylodeFacts,
  parseReleaseDate,
  countRustConstEntries,
  countMcpTools,
} from "./generate-waylode-facts.mjs";

describe("generate-waylode-facts", () => {
  it(
    "generates the canonical v0.2.0-beta.2 manifest deterministically from live repo contracts",
    () => {
      const first = generateWaylodeFacts();
      const second = generateWaylodeFacts();
      expect(first).toEqual(second);

      expect(first.version).toBe("0.2.0-beta.2");
      expect(first.releaseTag).toBe("v0.2.0-beta.2");
      expect(first.releaseDate).toBe("2026-12-05");
      expect(first.releaseUrl).toBe("https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.2");

      expect(first.mcp.tools).toEqual({
        total: 86,
        waylode: 74,
        codeintel: 7,
        devmap: 12,
      });
      expect(first.mcp.resources).toEqual({
        total: 17,
        facets: 15,
        serverDocs: 2,
      });
      expect(first.mcp.prompts).toBe(4);

      expect(first.ipc.handlers).toBe(473);
      expect(first.ipc.orphans).toBe(0);
      expect(first.ipc.missing).toBe(0);

      expect(first.wireTypes).toEqual({
        contracts: 178,
        structs: 460,
        fields: 3313,
      });

      expect(first.shippedFeatures).toEqual({
        aimdLandQueue: true,
        pureOdbMergeTrain: true,
        gitReplayStackRestacking: true,
        privacyAndPermissions: true,
      });
    },
    30_000,
  );

  it(
    "exits 0 and emits valid JSON when invoked as a CLI script",
    () => {
      const res = spawnSync(
        process.execPath,
        [path.join(REPO_ROOT, "scripts", "generate-waylode-facts.mjs")],
        { cwd: REPO_ROOT, encoding: "utf8" },
      );
      expect(res.status).toBe(0);
      const parsed = JSON.parse(res.stdout);
      expect(parsed.releaseTag).toBe("v0.2.0-beta.2");
      expect(parsed.ipc.handlers).toBe(473);
    },
    30_000,
  );

  it("fails when check-ipc-contract.mjs reports a failing contract", () => {
    expect(() =>
      generateWaylodeFacts({
        runNodeJson: (scriptPath) => {
          if (scriptPath.endsWith("check-ipc-contract.mjs")) {
            return { ok: false, registeredCount: 473, orphans: ["cmd_orphan"], missing: [] };
          }
          return [{ label: "a", rustCount: 1, fieldCount: 1, ok: true }];
        },
      }),
    ).toThrow(/check-ipc-contract\.mjs/);
  });

  it("fails when check-coverage-types.mjs reports a failing contract", () => {
    expect(() =>
      generateWaylodeFacts({
        runNodeJson: (scriptPath) => {
          if (scriptPath.endsWith("check-ipc-contract.mjs")) {
            return { ok: true, registeredCount: 473, invokedCount: 473, annotatedCount: 473, orphans: [], missing: [] };
          }
          return [{ label: "drifted", rustCount: 2, fieldCount: 10, ok: false }];
        },
      }),
    ).toThrow(/Wire-type contract failed/);
  });

  it("fails with non-zero exit when an invoked checker script exits non-zero", () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "waylode-facts-fail-"));
    const failingScript = path.join(tmpDir, "fail.mjs");
    fs.writeFileSync(failingScript, "process.exit(1);\n", "utf8");
    try {
      expect(() =>
        generateWaylodeFacts({
          ipcScript: failingScript,
        }),
      ).toThrow(/failed with exit code 1/);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("parses changelog dates, rust const entries, and MCP tool counts cleanly", () => {
    expect(parseReleaseDate("## [0.2.0-beta.2] - 2026-12-05\n", "0.2.0-beta.2")).toBe("2026-12-05");
    expect(() => parseReleaseDate("## [0.1.0] - 2026-01-01\n", "0.2.0-beta.2")).toThrow();
    expect(
      countRustConstEntries(
        "const FACETS: &[Facet] = &[\n    Facet { name: \"a\" },\n    Facet { name: \"b\" },\n];",
        "FACETS",
        "Facet",
      ),
    ).toBe(2);
    expect(
      countMcpTools({
        waylode_status: {},
        waylode_codeintel_search: {},
        devmap_search: {},
      }),
    ).toEqual({ total: 3, waylode: 2, codeintel: 1, devmap: 1 });
  });
});
