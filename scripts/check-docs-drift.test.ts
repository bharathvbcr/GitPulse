import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  checkGapsInventory,
  checkHarnessManifest,
  checkSkillToolReferences,
  checkTerminalProtocolDocs,
  checkWikiPercentLinks,
  renderGapsMarkdown,
  renderMcpToolsBlock,
  renderRustHarnessAllowlist,
  renderSwiftHarnessAllowlist,
  runDocsDrift,
} from "./check-docs-drift.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const tempDirs: string[] = [];

function makeTempRepo(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-docs-drift-"));
  tempDirs.push(dir);
  const write = (rel: string, content: string) => {
    const abs = path.join(dir, rel);
    mkdirSync(path.dirname(abs), { recursive: true });
    writeFileSync(abs, content, "utf8");
  };

  write(
    "src-tauri/src/mcp/tool_input_schemas.snapshot.json",
    JSON.stringify(
      {
        devmap_impact: { properties: { target: { type: "string" }, depth: { type: "number" } }, required: ["target"] },
        waylode_status: { properties: { repo_path: { type: "string" } }, required: [] },
      },
      null,
      2,
    ),
  );
  write(
    "src-tauri/src/mcp/prompts.rs",
    `pub fn prompts() {\n  Prompt { name: "waylode_preflight".into() }\n}\n`,
  );
  write("src-tauri/src/terminal/host/proto.rs", "pub const PROTOCOL: u32 = 6;\n");
  write(
    "wiki/MCP and Agents.md",
    "# MCP and Agents\n\n## Tools\n\n| Tool | When |\n| --- | --- |\n| `waylode_status` | Status |\n\nPrompts: `waylode_preflight`.\n",
  );
  write(".agents/skills/devmap/SKILL.md", "Use `devmap_impact` for blast radius.\n");
  write("plugins/waylode/skills/insights/SKILL.md", "Use `waylode_status` and `waylode_preflight`.\n");
  write("docs/TERMINAL_HOST.md", "`waylode-ptyd` uses protocol 6.\n");
  write("docs/README.md", "See [MCP and Agents](<../wiki/MCP and Agents.md>) and [gaps.md](gaps.md).\n");
  write("README.md", "Terminal host `waylode-ptyd` protocol 6.\n");
  write("src/App.svelte", "<main>app</main>\n");
  write("harness/alpha.html", "<!doctype html><html></html>\n");
  write("harness/bench.html", "<!doctype html><html></html>\n");
  write(
    "harness/manifest.json",
    JSON.stringify(
      {
        version: 1,
        harnesses: {
          alpha: { kind: "ci-regression", deadline_seconds: 60, components: ["src/App.svelte"] },
          bench: { kind: "benchmark", deadline_seconds: 120, components: ["src/App.svelte"] },
        },
      },
      null,
      2,
    ),
  );
  write(
    "scripts/webkit-regressions.swift",
    'guard\n      ["/harness/alpha.html"].contains(url.path) else {\n  return\n}\n',
  );
  write(
    "src-tauri/examples/webview_regressions.rs",
    'const ALLOWED_HARNESS_PATHS: &[&str] = &[\n    "/harness/alpha.html",\n];\n',
  );
  write(
    "docs/gaps.json",
    JSON.stringify(
      {
        version: 1,
        gaps: [
          {
            id: "G-01",
            status: "open",
            owning_loop: "terminal",
            summary: "Example tracked gap.",
            evidence: ["src-tauri/src/terminal/host/proto.rs:1"],
          },
        ],
      },
      null,
      2,
    ),
  );
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("scripts/check-docs-drift.mjs", () => {
  it("passes cleanly on the real repository", () => {
    const res = runDocsDrift({ repoRoot: REPO_ROOT, write: false });
    expect(res.errors).toEqual([]);
    expect(res.ok).toBe(true);
    expect(res.stats.mcpTools).toBe(86);
    expect(res.stats.mcpPrompts).toBeGreaterThanOrEqual(4);
    expect(res.stats.terminalProtocol).toBe(6);
  });

  it("fails before --write on legacy MCP table and missing gaps.md, then --write is idempotent", () => {
    const dir = makeTempRepo();
    const before = runDocsDrift({ repoRoot: dir, write: false });
    expect(before.ok).toBe(false);
    expect(before.errors.some((e) => e.includes("wiki/MCP and Agents.md"))).toBe(true);
    expect(before.errors.some((e) => e.includes("docs/gaps.md"))).toBe(true);

    const firstWrite = runDocsDrift({ repoRoot: dir, write: true });
    expect(firstWrite.errors).toEqual([]);
    expect(firstWrite.ok).toBe(true);

    const mcpAfter1 = readFileSync(path.join(dir, "wiki", "MCP and Agents.md"), "utf8");
    const gapsAfter1 = readFileSync(path.join(dir, "docs", "gaps.md"), "utf8");
    expect(mcpAfter1).toContain("<!-- generated:mcp-tools:start -->");
    expect(mcpAfter1).toContain("`devmap_impact`");
    expect(mcpAfter1).toContain("`waylode_status`");
    expect(gapsAfter1).toContain("G-01");

    const secondWrite = runDocsDrift({ repoRoot: dir, write: true });
    expect(secondWrite.ok).toBe(true);
    expect(readFileSync(path.join(dir, "wiki", "MCP and Agents.md"), "utf8")).toBe(mcpAfter1);
    expect(readFileSync(path.join(dir, "docs", "gaps.md"), "utf8")).toBe(gapsAfter1);

    const verified = runDocsDrift({ repoRoot: dir, write: false });
    expect(verified.ok).toBe(true);
  });

  it("rejects nonexistent devmap_* and waylode_* tool references in skill files", () => {
    const dir = makeTempRepo();
    writeFileSync(
      path.join(dir, ".agents/skills/devmap/SKILL.md"),
      "Call `devmap_doc_drift` and `waylode_ghost_tool`.\n",
    );
    const snapshot = { devmap_impact: {}, waylode_status: {} };
    const errors = checkSkillToolReferences(dir, snapshot, new Set(["waylode_preflight"]));
    expect(errors.length).toBe(2);
    expect(errors[0]).toContain("devmap_doc_drift");
    expect(errors[1]).toContain("waylode_ghost_tool");
  });

  it("catches stale waylode-ptyd protocol 5 references across docs and wiki", () => {
    const dir = makeTempRepo();
    writeFileSync(path.join(dir, "docs/TERMINAL_HOST.md"), "| `waylode-ptyd` | protocol 5 |\n");
    const errors = checkTerminalProtocolDocs(dir, 6);
    expect(errors.length).toBe(1);
    expect(errors[0]).toContain("protocol 5");
    expect(errors[0]).toContain("expected 6");
  });

  it("catches %20-encoded wiki links in docs/", () => {
    const dir = makeTempRepo();
    writeFileSync(path.join(dir, "docs/README.md"), "See [MCP](../wiki/MCP%20and%20Agents.md).\n");
    const errors = checkWikiPercentLinks(dir);
    expect(errors.length).toBe(1);
    expect(errors[0]).toContain("%20");
  });

  it("rejects broken file:line citations and Labs leakage in docs/gaps.json", () => {
    const dir = makeTempRepo();
    writeFileSync(
      path.join(dir, "docs/gaps.json"),
      JSON.stringify({
        version: 1,
        gaps: [
          {
            id: "G-BAD",
            status: "open",
            owning_loop: "labs",
            summary: "Leaks GitPulse-labs private relay.",
            evidence: ["src-tauri/src/terminal/host/proto.rs:999", "does/not/exist.rs:1"],
          },
        ],
      }),
    );
    const errors = checkGapsInventory(dir, { write: false });
    expect(errors.some((e) => e.includes("Labs/public boundary"))).toBe(true);
    expect(errors.some((e) => e.includes("out of bounds"))).toBe(true);
    expect(errors.some((e) => e.includes("does not exist"))).toBe(true);
  });

  it("catches unclassified harness/*.html files and out-of-sync Swift/Rust allowlists, and repairs allowlists with --write", () => {
    const dir = makeTempRepo();
    writeFileSync(path.join(dir, "harness/unlisted.html"), "<!doctype html><html></html>\n");
    const unlistedErrors = checkHarnessManifest(dir, { write: false });
    expect(unlistedErrors.some((e) => e.includes("Unclassified harness/*.html") && e.includes("unlisted"))).toBe(true);

    rmSync(path.join(dir, "harness/unlisted.html"));
    writeFileSync(
      path.join(dir, "scripts/webkit-regressions.swift"),
      'guard\n      ["/harness/stale.html"].contains(url.path) else {\n  return\n}\n',
    );
    writeFileSync(
      path.join(dir, "src-tauri/examples/webview_regressions.rs"),
      'const ALLOWED_HARNESS_PATHS: &[&str] = &[\n    "/harness/stale.html",\n];\n',
    );
    const driftErrors = checkHarnessManifest(dir, { write: false });
    expect(driftErrors.some((e) => e.includes("webkit-regressions.swift"))).toBe(true);
    expect(driftErrors.some((e) => e.includes("webview_regressions.rs"))).toBe(true);

    const fixed = checkHarnessManifest(dir, { write: true });
    expect(fixed).toEqual([]);
    expect(readFileSync(path.join(dir, "scripts/webkit-regressions.swift"), "utf8")).toContain(
      renderSwiftHarnessAllowlist(["alpha"]),
    );
    expect(readFileSync(path.join(dir, "src-tauri/examples/webview_regressions.rs"), "utf8")).toContain(
      renderRustHarnessAllowlist(["alpha"]),
    );
  });

  it("renders deterministic MCP table and gaps markdown", () => {
    const block = renderMcpToolsBlock({
      z_tool: { properties: { b: {}, a: {} }, required: ["a"] },
      a_tool: { properties: {}, required: [] },
    });
    expect(block.indexOf("`a_tool`")).toBeLessThan(block.indexOf("`z_tool`"));
    expect(block).toContain("| `z_tool` | `a` | `b` |");

    const md = renderGapsMarkdown({
      schema_version: 1,
      gaps: [{ id: "G-1", status: "open", owning_loop: "core", summary: "Test", evidence: ["README.md:1"] }],
    });
    expect(md).toContain("| `G-1` | `open` | `core` | Test | `README.md:1` |");
  });
});
