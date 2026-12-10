import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AgentConfigWorkspace from "./AgentConfigWorkspace.svelte";

describe("AgentConfigWorkspace", () => {
  it("renders the top sync bar and all 4 inventory tree groups", () => {
    const { body } = render(AgentConfigWorkspace, { props: { active: true } });
    expect(body).toContain('data-testid="agent-config-workspace"');
    expect(body).toContain('data-testid="agent-config-sync-bar"');
    expect(body).toContain('data-testid="agent-config-inventory"');
    expect(body).toContain('data-testid="inventory-group-config"');
    expect(body).toContain('data-testid="inventory-group-rules"');
    expect(body).toContain('data-testid="inventory-group-mcp"');
    expect(body).toContain('data-testid="inventory-group-prompts"');
    expect(body).toContain("Turn Checkpoints");
    expect(body).toContain("Tool Family Gates");
    expect(body).toContain("Host Sync");
    expect(body).toContain("Prompt Library");
  });
});
