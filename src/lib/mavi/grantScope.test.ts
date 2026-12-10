import { describe, expect, it } from "vitest";
import {
  INLINE_GRANT_DURATIONS,
  deriveBashArgvPrefix,
  deriveEditPathGlob,
  deriveMaviGrantScope,
} from "./grantScope";
import type { ToolItem } from "./types";

function makeTool(name: string, input: Record<string, unknown>): ToolItem {
  return {
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: { requestId: "req-1", state: "open", reason: null },
    background: false,
    startedAt: null,
  };
}

describe("grantScope", () => {
  it("exposes 15 min and 1 hour inline grant durations", () => {
    expect(INLINE_GRANT_DURATIONS).toEqual([
      { label: "15 min", ttlSecs: 900 },
      { label: "1 hour", ttlSecs: 3600 },
    ]);
  });

  it("derives clean 1-to-2 token argv prefixes for Bash commands", () => {
    expect(deriveBashArgvPrefix("cargo test --workspace")).toBe("cargo test");
    expect(deriveBashArgvPrefix("git status --short")).toBe("git status");
    expect(deriveBashArgvPrefix("ls -la src")).toBe("ls");
    expect(deriveBashArgvPrefix("RUST_LOG=debug cargo check")).toBe("cargo check");
    expect(deriveBashArgvPrefix("cargo test && echo done")).toBe("cargo test");
    expect(deriveBashArgvPrefix("   ")).toBeNull();
    expect(deriveBashArgvPrefix("$(whoami)")).toBeNull();
  });

  it("derives command capability scopes for local Bash tools", () => {
    const scope = deriveMaviGrantScope(makeTool("Bash", { command: "cargo test -p waylode" }), "/repo");
    expect(scope).toEqual({
      kind: "command",
      argvPrefixes: ["cargo test"],
      pathGlobs: [],
      value: "cargo test",
      kindLabel: "Command prefix",
      reason: 'Inline grant from Mavi for "cargo test"',
    });
  });

  it("derives repository-relative path globs for edit tools", () => {
    const edit = makeTool("Edit", { file_path: "/repo/src/lib/app.ts" });
    expect(deriveEditPathGlob(edit, "/repo")).toBe("src/lib/app.ts");
    expect(deriveMaviGrantScope(edit, "/repo")).toEqual({
      kind: "path",
      argvPrefixes: [],
      pathGlobs: ["src/lib/app.ts"],
      value: "src/lib/app.ts",
      kindLabel: "Path",
      reason: 'Inline grant from Mavi for Edit on "src/lib/app.ts"',
    });

    const writeRel = makeTool("Write", { file_path: "./docs/notes.md" });
    expect(deriveEditPathGlob(writeRel, "/repo")).toBe("docs/notes.md");
  });

  it("rejects paths outside the repository root, parent traversals, missing roots, and unsupported tools", () => {
    expect(deriveEditPathGlob(makeTool("Edit", { file_path: "/other/file.ts" }), "/repo")).toBeNull();
    expect(deriveEditPathGlob(makeTool("Edit", { file_path: "../secret.txt" }), "/repo")).toBeNull();
    expect(deriveMaviGrantScope(makeTool("Bash", { command: "cargo test" }), null)).toBeNull();
    expect(deriveMaviGrantScope(makeTool("WebFetch", { url: "https://example.com" }), "/repo")).toBeNull();
  });
});
