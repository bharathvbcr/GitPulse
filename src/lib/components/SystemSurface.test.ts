import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { get } from "svelte/store";
import SystemSurface from "./SystemSurface.svelte";
import { interfaceStore } from "../stores/interfaceStore";

const here = dirname(fileURLToPath(import.meta.url));
const noticeSource = readFileSync(join(here, "InterruptedAgentsNotice.svelte"), "utf8");
const tabBarSource = readFileSync(join(here, "RepoTabBar.svelte"), "utf8");

afterEach(() => {
  interfaceStore.setGlobalSurface("repository");
  interfaceStore.setSystemTab("host-load");
});

describe("SystemSurface", () => {
  it("renders all three sub-tabs without an active repository", () => {
    interfaceStore.openSystemSurface("host-load");
    const { body } = render(SystemSurface);
    expect(body).toContain("System");
    expect(body).toContain("Host Load");
    expect(body).toContain("Terminal Recovery");
    expect(body).toContain("Agent &amp; MCP");
    expect(body).toContain('data-testid="system-surface"');
    expect(body).toContain('data-testid="system-tab-host-load"');
    expect(body).toContain('data-testid="system-tab-terminal-recovery"');
    expect(body).toContain('data-testid="system-tab-agent-mcp"');
  });

  it("switches rendered content according to the selected system sub-tab", () => {
    interfaceStore.openSystemSurface("terminal-recovery");
    expect(get(interfaceStore).globalSurface).toBe("system");
    expect(get(interfaceStore).systemTab).toBe("terminal-recovery");
    const recovery = render(SystemSurface).body;
    expect(recovery).toContain('data-testid="system-tab-terminal-recovery"');
    expect(recovery).toContain('aria-pressed="true"');

    interfaceStore.openSystemSurface("agent-mcp");
    expect(get(interfaceStore).systemTab).toBe("agent-mcp");
    const mcp = render(SystemSurface).body;
    expect(mcp).toContain('data-testid="system-tab-agent-mcp"');
  });

  it("wires InterruptedAgentsNotice and RepoTabBar to the System surface", () => {
    expect(noticeSource).toContain('interfaceStore.openSystemSurface("terminal-recovery")');
    expect(tabBarSource).toContain('surfaceDisabled("system"');
    expect(tabBarSource).toContain("interfaceStore.setSystemOpen(false)");
  });
});
