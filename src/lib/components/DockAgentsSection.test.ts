import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DockAgentsSection from "./DockAgentsSection.svelte";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "DockAgentsSection.svelte"), "utf8");

describe("DockAgentsSection (retired dock roster)", () => {
  it("contains no duplicate agent roster, search bar, status filters, or attention tray", () => {
    const { body } = render(DockAgentsSection, {
      props: {
        here: [],
        elsewhere: [],
        launchers: [],
        followAgent: false,
        canFollow: false,
        onSelect: vi.fn(),
        onGoTo: vi.fn(),
        onLaunch: vi.fn(),
        onToggleFollow: vi.fn(),
      },
    });
    expect(body).not.toContain("dock-agents-attention-tray");
    expect(body).not.toContain("dock-agents-repo-group");
    expect(body).not.toContain("dock-agents-search");
    expect(source).toContain("Open Agents");
    expect(source).toContain("onOpenGlobalAgents");
  });
});
