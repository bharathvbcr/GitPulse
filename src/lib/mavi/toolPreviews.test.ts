import { describe, expect, it } from "vitest";
import {
  buildToolPreview,
  hasBashShellMetacharacters,
  parseMcpToolName,
  parseUrlHost,
  sessionRuleOptionsFor,
} from "./toolPreviews";
import type { ToolItem } from "./types";

function makeTool(name: string, input: Record<string, unknown>, hiddenBytes?: number): ToolItem {
  return {
    kind: "tool",
    id: `t-${name}`,
    turn: 1,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-1",
      state: "open",
      reason: null,
      ...(hiddenBytes !== undefined ? { hiddenBytes } : {}),
    },
    background: false,
    startedAt: null,
  };
}

describe("toolPreviews", () => {
  it("builds structured previews for WebFetch, WebSearch, Read, Grep, Glob, Task, Agent, and mcp__*", () => {
    const webFetch = buildToolPreview(
      makeTool("WebFetch", { url: "https://Docs.RS/serde/latest", prompt: "Summarize macros" }),
      "/repo",
    );
    expect(webFetch?.kind).toBe("web_fetch");
    expect(webFetch?.badge).toBe("docs.rs");
    expect(webFetch?.fields.some((f) => f.label === "Host" && f.value === "docs.rs")).toBe(true);
    expect(webFetch?.rawJson).toContain("https://Docs.RS/serde/latest");

    const webSearch = buildToolPreview(
      makeTool("WebSearch", { query: "svelte 5 runes", allowed_domains: ["svelte.dev"] }),
      "/repo",
    );
    expect(webSearch?.kind).toBe("web_search");
    expect(webSearch?.fields.some((f) => f.label === "Query" && f.value === "svelte 5 runes")).toBe(true);

    const read = buildToolPreview(
      makeTool("Read", { file_path: "/repo/src/lib/app.ts", offset: 10, limit: 40 }),
      "/repo",
    );
    expect(read?.kind).toBe("read");
    expect(read?.fields.some((f) => f.label === "File" && f.value === "src/lib/app.ts")).toBe(true);
    expect(read?.fields.some((f) => f.label === "Range" && f.value.includes("10"))).toBe(true);

    const grep = buildToolPreview(
      makeTool("Grep", { pattern: "SessionRuleLedger", path: "/repo/src-tauri", glob: "*.rs" }),
      "/repo",
    );
    expect(grep?.kind).toBe("grep");
    expect(grep?.fields.some((f) => f.label === "Pattern" && f.value === "SessionRuleLedger")).toBe(true);

    const glob = buildToolPreview(
      makeTool("Glob", { pattern: "**/*.svelte", path: "/repo/src" }),
      "/repo",
    );
    expect(glob?.kind).toBe("glob");
    expect(glob?.fields.some((f) => f.label === "Pattern" && f.value === "**/*.svelte")).toBe(true);

    for (const agentTool of ["Task", "Agent"] as const) {
      const sub = buildToolPreview(
        makeTool(agentTool, {
          description: "Inspect policy gate",
          subagent_type: "Explore",
          prompt: "Check check_command callers",
        }),
        "/repo",
      );
      expect(sub?.kind).toBe("subagent");
      expect(sub?.badge).toBe("Explore");
    }

    const mcp = buildToolPreview(
      makeTool("mcp__github__get_issue", { repo: "owner/repo", number: 42 }),
      "/repo",
    );
    expect(mcp?.kind).toBe("mcp");
    expect(mcp?.badge).toBe("MCP · github");
    expect(mcp?.fields.some((f) => f.label === "Server" && f.value === "github")).toBe(true);
    expect(mcp?.fields.some((f) => f.label === "Tool" && f.value === "get_issue")).toBe(true);
  });

  it("returns null for Bash, edit tools, AskUserQuestion, and hidden-input requests", () => {
    expect(buildToolPreview(makeTool("Bash", { command: "git status" }), "/repo")).toBeNull();
    expect(buildToolPreview(makeTool("Edit", { file_path: "/repo/a.ts" }), "/repo")).toBeNull();
    expect(buildToolPreview(makeTool("Write", { file_path: "/repo/a.ts" }), "/repo")).toBeNull();
    expect(buildToolPreview(makeTool("AskUserQuestion", { questions: [] }), "/repo")).toBeNull();
    expect(buildToolPreview(makeTool("WebFetch", { url: "https://docs.rs" }, 4096), "/repo")).toBeNull();
  });

  it("derives valid session rule options and excludes AskUserQuestion, hiddenBytes, and chained Bash", () => {
    expect(sessionRuleOptionsFor(makeTool("AskUserQuestion", { questions: [] }), "/repo")).toEqual([]);
    expect(sessionRuleOptionsFor(makeTool("WebFetch", { url: "https://docs.rs" }, 1024), "/repo")).toEqual([]);

    const fetchOpts = sessionRuleOptionsFor(makeTool("WebFetch", { url: "https://docs.rs/x" }), "/repo");
    expect(fetchOpts.map((o) => o.scope)).toEqual(["domain_host"]);

    const mcpOpts = sessionRuleOptionsFor(makeTool("mcp__linear__get_issue", { id: "1" }), "/repo");
    expect(mcpOpts.map((o) => o.scope)).toEqual(["exact_tool"]);

    const readOpts = sessionRuleOptionsFor(makeTool("Read", { file_path: "/repo/src/lib/a.ts" }), "/repo");
    expect(readOpts.map((o) => o.scope)).toEqual(["file_prefix"]);
    expect(readOpts[0]?.detail).toBe("src/lib/");

    const safeBashOpts = sessionRuleOptionsFor(makeTool("Bash", { command: "git status" }), "/repo");
    expect(safeBashOpts.map((o) => o.scope)).toEqual(["exact_command", "read_only_command"]);

    const mutatingBashOpts = sessionRuleOptionsFor(makeTool("Bash", { command: "cargo build" }), "/repo");
    expect(mutatingBashOpts.map((o) => o.scope)).toEqual(["exact_command"]);

    // Chaining, pipes, redirections, and substitutions are never offered a session rule
    for (const bad of [
      "git status && rm -rf /",
      "git status; id",
      "git status | sh",
      "git status > /tmp/out",
      "echo $(id)",
      "echo `id`",
      "FOO=bar git status",
    ]) {
      expect(sessionRuleOptionsFor(makeTool("Bash", { command: bad }), "/repo")).toEqual([]);
    }
  });

  it("parses URL hosts, MCP tool names, and Bash metacharacters accurately", () => {
    expect(parseUrlHost("https://API.GitHub.com/repos")).toBe("api.github.com");
    expect(parseUrlHost("file:///etc/passwd")).toBeNull();
    expect(parseMcpToolName("mcp__waylode__insights")).toEqual({ server: "waylode", tool: "insights" });
    expect(parseMcpToolName("WebFetch")).toBeNull();
    expect(hasBashShellMetacharacters("git log --grep 'a;b'")).toBe(false);
    expect(hasBashShellMetacharacters("git status && id")).toBe(true);
  });
});
