import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import type { ToolItem } from "../../mavi/types";

function makeTool(name: string, input: Record<string, unknown>, hiddenBytes?: number): ToolItem {
  return {
    kind: "tool",
    id: `tool-${name}`,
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

describe("MaviApproval structured previews and session rule selector", () => {
  it("renders structured preview, collapsed raw JSON drawer, and Remember for session selector for WebFetch", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: makeTool("WebFetch", {
          url: "https://docs.rs/serde/latest/serde/",
          prompt: "Extract derive attributes",
        }),
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-tool-preview"');
    expect(body).toContain('data-preview-kind="web_fetch"');
    expect(body).toContain("docs.rs");
    expect(body).toContain("Extract derive attributes");
    expect(body).toContain('data-testid="mavi-raw-json-drawer"');
    expect(body).toContain("Raw JSON");
    expect(body).toContain("Remember for session");
    expect(body).toContain('data-testid="mavi-remember-scope"');
    expect(body).toContain("Allow host docs.rs");
  });

  it("renders structured preview and MCP scope option for mcp__* tools", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: makeTool("mcp__github__get_issue", { repo: "bharathvbcr/GitPulse", number: 99 }),
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain('data-preview-kind="mcp"');
    expect(body).toContain("MCP · github");
    expect(body).toContain("get_issue");
    expect(body).toContain("Allow MCP tool github/get_issue");
  });

  it("renders structured previews for WebSearch, Read, Grep, Glob, Task, and Agent", () => {
    const cases: [string, Record<string, unknown>, string][] = [
      ["WebSearch", { query: "rust shlex" }, "web_search"],
      ["Read", { file_path: "/repo/src/main.ts", offset: 1, limit: 20 }, "read"],
      ["Grep", { pattern: "check_command", path: "/repo/src-tauri" }, "grep"],
      ["Glob", { pattern: "**/*.ts", path: "/repo/src" }, "glob"],
      ["Task", { description: "Audit policy", subagent_type: "Explore", prompt: "Inspect" }, "subagent"],
      ["Agent", { description: "Review tests", subagent_type: "general-purpose", prompt: "Check" }, "subagent"],
    ];
    for (const [name, input, expectedKind] of cases) {
      const { body } = render(MaviApproval, {
        props: {
          tool: makeTool(name, input),
          root: "/repo",
          onAnswer: async () => {},
        },
      });
      expect(body).toContain(`data-preview-kind="${expectedKind}"`);
      expect(body).toContain('data-testid="mavi-raw-json-drawer"');
    }
  });

  it("hides Remember for session for hiddenBytes, AskUserQuestion, and chained Bash commands", () => {
    for (const tool of [
      makeTool("WebFetch", { url: "https://docs.rs" }, 2048),
      makeTool("AskUserQuestion", { questions: [] }),
      makeTool("Bash", { command: "git status && rm -rf /" }),
    ]) {
      const { body } = render(MaviApproval, {
        props: {
          tool,
          root: "/repo",
          onAnswer: async () => {},
        },
      });
      expect(body).not.toContain('data-testid="mavi-remember-scope"');
    }
  });
});
