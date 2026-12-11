import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AgentHistoryView from "../components/AgentHistoryView.svelte";
import { setAgentHistoryCategory } from "./navigation";

describe("AgentHistoryView SSR", () => {
  it("renders all five read-only category tabs", () => {
    setAgentHistoryCategory("terminal-logs");
    const { body } = render(AgentHistoryView);
    expect(body).toContain("Terminal logs");
    expect(body).toContain("Action log");
    expect(body).toContain("Conversations");
    expect(body).toContain("Git refs");
    expect(body).toContain("MCP stats");
    expect(body).toContain("Read-only");
    expect(body).toContain('data-testid="agent-history-terminal-logs"');
  });

  it("renders each category pane cleanly when selected", () => {
    for (const [category, testId] of [
      ["action-log", "agent-history-action-log"],
      ["conversations", "agent-history-conversations"],
      ["git-refs", "agent-history-git-refs"],
      ["mcp-stats", "agent-history-mcp-stats"],
    ] as const) {
      setAgentHistoryCategory(category);
      const { body } = render(AgentHistoryView);
      expect(body).toContain(`data-testid="${testId}"`);
    }
  });
});
