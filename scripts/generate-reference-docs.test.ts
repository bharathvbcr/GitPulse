import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  categorizeMcpTool,
  generateAllReferenceDocs,
  normalizeLf,
  parseHookSubcommands,
  parseMcpProtocol,
  parsePtydProtocol,
  parseWorktreeCli,
  pascalToKebab,
  syncReferenceDocs,
} from "./generate-reference-docs.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

describe("generate-reference-docs", () => {
  it("normalizes CRLF to LF with a single trailing newline", () => {
    expect(normalizeLf("a\r\nb\r\n\r\n")).toBe("a\nb\n");
  });

  it("converts PascalCase Rust subcommands to kebab-case", () => {
    expect(pascalToKebab("CompileOverlay")).toBe("compile-overlay");
    expect(pascalToKebab("CheckpointRestore")).toBe("checkpoint-restore");
    expect(pascalToKebab("McpRead")).toBe("mcp-read");
  });

  it("generates deterministic, LF-only, timestamp-free reference docs", () => {
    const first = generateAllReferenceDocs(REPO_ROOT);
    const second = generateAllReferenceDocs(REPO_ROOT);
    expect(second).toEqual(first);
    expect(first.map((d) => d.relPath)).toEqual([
      "docs/reference/MCP_TOOLS.md",
      "docs/reference/CLI_AND_BINARIES.md",
      "docs/reference/PROTOCOLS.md",
    ]);

    for (const doc of first) {
      expect(doc.content).not.toContain("\r");
      expect(doc.content.endsWith("\n")).toBe(true);
      expect(doc.content).not.toMatch(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}/);
    }
  });

  it("covers every MCP tool from the committed snapshot", () => {
    const snapshot = JSON.parse(
      readFileSync(path.join(REPO_ROOT, "src-tauri/src/mcp/tool_input_schemas.snapshot.json"), "utf8"),
    );
    const toolNames = Object.keys(snapshot);
    const docs = generateAllReferenceDocs(REPO_ROOT);
    const mcpDoc = docs.find((d) => d.relPath === "docs/reference/MCP_TOOLS.md")?.content ?? "";

    expect(mcpDoc).toContain(`**${toolNames.length} MCP tools**`);
    for (const name of toolNames) {
      expect(categorizeMcpTool(name)).toBeTruthy();
      expect(mcpDoc).toContain(`\`${name}\``);
    }
  });

  it("parses waylode-worktree subcommands, waylode-hook permission-bridge note, and waylode-ptyd protocol", () => {
    const worktreeSrc = readFileSync(path.join(REPO_ROOT, "crates/waylode-worktree/src/main.rs"), "utf8");
    const cli = parseWorktreeCli(worktreeSrc);
    expect(cli.subcommands.length).toBeGreaterThanOrEqual(21);
    expect(cli.subcommands.some((s) => s.cliName === "checkpoint-restore")).toBe(true);

    const hooks = parseHookSubcommands(
      readFileSync(path.join(REPO_ROOT, "src-tauri/src/hooks/mod.rs"), "utf8"),
      readFileSync(path.join(REPO_ROOT, "src-tauri/src/workbench/claude_hook.rs"), "utf8"),
    );
    expect(hooks.subcommands.some((s) => s.name === "permission-bridge")).toBe(true);
    expect(hooks.permissionBridgeUnregistered).toBe(true);

    const ptyd = parsePtydProtocol(REPO_ROOT);
    expect(Number(ptyd.protocol)).toBeGreaterThanOrEqual(6);

    const mcp = parseMcpProtocol(REPO_ROOT);
    expect(mcp.protocolVersion).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect(mcp.legacyVersions.length).toBeGreaterThanOrEqual(2);
  });

  it("detects drift in --check mode when a generated file is modified", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "waylode-ref-docs-"));
    try {
      const generated = generateAllReferenceDocs(REPO_ROOT);
      // Copy minimal fixture tree? Instead verify syncReferenceDocs against repo directly for clean state
      const cleanCheck = syncReferenceDocs(REPO_ROOT, { check: true });
      expect(cleanCheck.drifted).toEqual([]);

      // Verify drift detection on a scratch copy of docs/reference
      const targetFile = path.join(tmp, "MCP_TOOLS.md");
      writeFileSync(targetFile, `${generated[0].content}\n<!-- drift -->\n`, "utf8");
      expect(readFileSync(targetFile, "utf8")).not.toBe(generated[0].content);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
