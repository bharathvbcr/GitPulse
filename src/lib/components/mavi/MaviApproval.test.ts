import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import type { SessionRuleSuggestion, ToolItem } from "../../mavi/types";

function makeTool(
  name: string,
  input: Record<string, unknown>,
  opts: { sessionRules?: readonly SessionRuleSuggestion[]; hiddenBytes?: number } = {},
): ToolItem {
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
      requestId: `req-${name}`,
      state: "open",
      reason: null,
      ...(opts.hiddenBytes !== undefined ? { hiddenBytes: opts.hiddenBytes } : {}),
      ...(opts.sessionRules ? { sessionRules: opts.sessionRules } : {}),
    },
    background: false,
    startedAt: null,
  };
}

describe("MaviApproval structured previews and session rules", () => {
  it.each<[string, Record<string, unknown>, string, string[]]>([
    [
      "WebFetch",
      { url: "https://docs.rs/serde", prompt: "Extract derive docs" },
      "Web fetch",
      ["URL", "https://docs.rs/serde", "Prompt", "Extract derive docs"],
    ],
    [
      "WebSearch",
      { query: "tauri 2 ipc", allowed_domains: ["v2.tauri.app"] },
      "Web search",
      ["Query", "tauri 2 ipc", "Allowed domains", "v2.tauri.app"],
    ],
    [
      "Read",
      { file_path: "/repo/src/lib/mavi/reduce.ts", offset: 380, limit: 40 },
      "Read file",
      ["Path", "src/lib/mavi/reduce.ts", "Lines", "from line 380 (40 lines)"],
    ],
    [
      "Grep",
      { pattern: "permission_suggestions", path: "/repo/src-tauri", glob: "*.rs" },
      "Search files",
      ["Pattern", "permission_suggestions", "Path", "src-tauri", "Glob", "*.rs"],
    ],
    [
      "Glob",
      { pattern: "src/**/*.svelte", path: "/repo" },
      "Find files",
      ["Pattern", "src/**/*.svelte"],
    ],
    [
      "Task",
      { description: "Audit wire.rs", subagent_type: "Explore", prompt: "Inspect Pending::record" },
      "Subagent",
      ["Description", "Audit wire.rs", "Agent", "Explore", "Prompt", "Inspect Pending::record"],
    ],
    [
      "Agent",
      { description: "Check SSH modes", prompt: "Verify SSH_MODES" },
      "Subagent",
      ["Description", "Check SSH modes", "Prompt", "Verify SSH_MODES"],
    ],
    [
      "mcp__github__list_issues",
      { repo: "bharathvbcr/GitPulse", state: "open" },
      "list_issues",
      ["MCP · github", "repo", "bharathvbcr/GitPulse", "state", "open"],
    ],
  ])("renders structured preview and collapsed Raw JSON toggle for %s", (name, input, title, snippets) => {
    const { body } = render(MaviApproval, {
      props: {
        tool: makeTool(name, input),
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-tool-preview"');
    expect(body).toContain(title);
    for (const snippet of snippets) {
      expect(body).toContain(snippet);
    }
    // Raw JSON drawer exists and is collapsed by default (no open attribute on <details>).
    expect(body).toContain('data-testid="mavi-raw-json"');
    expect(body).toContain("Raw JSON");
    expect(body).not.toMatch(/<details[^>]*\bopen\b[^>]*data-testid="mavi-raw-json"/);
    expect(body).not.toMatch(/<details[^>]*data-testid="mavi-raw-json"[^>]*\bopen\b/);
  });

  it("renders Allow for session button with rule scope only when sanitized session rules exist", () => {
    const withRules = render(MaviApproval, {
      props: {
        tool: makeTool(
          "WebFetch",
          { url: "https://docs.rs/serde" },
          { sessionRules: [{ index: 0, label: "WebFetch (domain:docs.rs)", tools: ["WebFetch"] }] },
        ),
        root: "/repo",
        onAnswer: async () => {},
      },
    }).body;
    expect(withRules).toContain('data-testid="mavi-allow-session"');
    expect(withRules).toContain("Allow for session");
    expect(withRules).toContain("WebFetch (domain:docs.rs)");

    const withoutRules = render(MaviApproval, {
      props: {
        tool: makeTool("WebFetch", { url: "https://docs.rs/serde" }),
        root: "/repo",
        onAnswer: async () => {},
      },
    }).body;
    expect(withoutRules).not.toContain('data-testid="mavi-allow-session"');
    expect(withoutRules).not.toContain("Allow for session");
  });

  it("hides session-rule button and structured preview when hiddenBytes is set", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: makeTool(
          "WebFetch",
          {},
          {
            hiddenBytes: 1_500_000,
            sessionRules: [{ index: 0, label: "WebFetch", tools: ["WebFetch"] }],
          },
        ),
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("too large to show safely");
    expect(body).not.toContain('data-testid="mavi-allow-session"');
    expect(body).not.toContain('data-testid="mavi-tool-preview"');
  });
});
