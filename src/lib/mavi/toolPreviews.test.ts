import { describe, expect, it } from "vitest";
import { formatToolPreview, parseMcpToolName } from "./toolPreviews";

describe("toolPreviews", () => {
  it("formats WebFetch with URL, prompt, and raw JSON", () => {
    const preview = formatToolPreview(
      { name: "WebFetch", input: { url: "https://docs.rs/serde", prompt: "Summarize derive macros" } },
      "/repo",
    );
    expect(preview.title).toBe("Web fetch");
    expect(preview.fields).toEqual([
      { label: "URL", value: "https://docs.rs/serde", mono: true },
      { label: "Prompt", value: "Summarize derive macros", multiline: false },
    ]);
    expect(preview.rawJson).toContain('"url": "https://docs.rs/serde"');
  });

  it("formats WebSearch with query and domain filters", () => {
    const preview = formatToolPreview(
      {
        name: "WebSearch",
        input: { query: "svelte 5 runes", allowed_domains: ["svelte.dev"], blocked_domains: ["example.com"] },
      },
      "/repo",
    );
    expect(preview.title).toBe("Web search");
    expect(preview.fields).toEqual([
      { label: "Query", value: "svelte 5 runes" },
      { label: "Allowed domains", value: "svelte.dev", mono: true },
      { label: "Blocked domains", value: "example.com", mono: true },
    ]);
  });

  it("formats Read with repo-relative path and line range", () => {
    const preview = formatToolPreview(
      { name: "Read", input: { file_path: "/repo/src/main.ts", offset: 10, limit: 50 } },
      "/repo",
    );
    expect(preview.title).toBe("Read file");
    expect(preview.fields).toEqual([
      { label: "Path", value: "src/main.ts", mono: true },
      { label: "Lines", value: "from line 10 (50 lines)", mono: true },
    ]);
  });

  it("formats Grep and Glob with pattern and relative path", () => {
    const grep = formatToolPreview(
      { name: "Grep", input: { pattern: "Decision::parse", path: "/repo/src-tauri", glob: "*.rs", output_mode: "content" } },
      "/repo",
    );
    expect(grep.title).toBe("Search files");
    expect(grep.fields).toEqual([
      { label: "Pattern", value: "Decision::parse", mono: true },
      { label: "Path", value: "src-tauri", mono: true },
      { label: "Glob", value: "*.rs", mono: true },
      { label: "Output", value: "content", mono: true },
    ]);

    const glob = formatToolPreview(
      { name: "Glob", input: { pattern: "**/*.svelte", path: "/repo/src" } },
      "/repo",
    );
    expect(glob.title).toBe("Find files");
    expect(glob.fields).toEqual([
      { label: "Pattern", value: "**/*.svelte", mono: true },
      { label: "Path", value: "src", mono: true },
    ]);
  });

  it("formats Task and Agent with subagent metadata and multiline prompt", () => {
    const task = formatToolPreview(
      {
        name: "Task",
        input: { description: "Inspect wire.rs", subagent_type: "Explore", model: "sonnet", prompt: "Check Pending::record" },
      },
      "/repo",
    );
    expect(task.title).toBe("Subagent");
    expect(task.fields).toEqual([
      { label: "Description", value: "Inspect wire.rs" },
      { label: "Agent", value: "Explore", mono: true },
      { label: "Model", value: "sonnet", mono: true },
      { label: "Prompt", value: "Check Pending::record", multiline: true },
    ]);

    const agent = formatToolPreview(
      { name: "Agent", input: { description: "Run audit", prompt: "Audit SSH modes" } },
      "/repo",
    );
    expect(agent.title).toBe("Subagent");
    expect(agent.fields[0]).toEqual({ label: "Description", value: "Run audit" });
  });

  it("formats mcp__* tools with server badge and structured arguments", () => {
    expect(parseMcpToolName("mcp__github__list_issues")).toEqual({ server: "github", tool: "list_issues" });
    const preview = formatToolPreview(
      { name: "mcp__github__list_issues", input: { repo: "bharathvbcr/GitPulse", state: "open", limit: 10 } },
      "/repo",
    );
    expect(preview.title).toBe("list_issues");
    expect(preview.badge).toBe("MCP · github");
    expect(preview.fields).toEqual([
      { label: "repo", value: "bharathvbcr/GitPulse", mono: true, multiline: false },
      { label: "state", value: "open", mono: false, multiline: false },
      { label: "limit", value: "10", mono: true, multiline: false },
    ]);
  });
});
