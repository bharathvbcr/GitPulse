import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";
import MaviRail from "./MaviRail.svelte";
import MaviCustomizePopover from "./MaviCustomizePopover.svelte";
import { maviStore } from "../../mavi/store.svelte";

vi.mock("../../mavi/client", async () => {
  const actual = await vi.importActual<typeof import("../../mavi/client")>("../../mavi/client");
  return {
    ...actual,
    maviClient: {
      ...actual.maviClient,
      sshHosts: vi.fn(async () => []),
      harnesses: vi.fn(async () => []),
    },
  };
});

describe("Mavi harness registry UI components", () => {
  it("renders MaviNewThread with the agent & model pill for Claude Code, Codex, and Antigravity", () => {
    const claudeHtml = render(MaviNewThread, {
      props: { onStarted: () => {}, initialAgent: "claude" },
    }).body;
    expect(claudeHtml).toContain('data-testid="mavi-start-agent-pill"');
    expect(claudeHtml).toContain("Claude Code");

    const codexHtml = render(MaviNewThread, {
      props: { onStarted: () => {}, initialAgent: "codex" },
    }).body;
    expect(codexHtml).toContain("Codex");
    expect(codexHtml).toContain('data-testid="mavi-start-mode-pill"');

    const agyHtml = render(MaviNewThread, {
      props: { onStarted: () => {}, initialAgent: "agy" },
    }).body;
    expect(agyHtml).toContain("Antigravity");
  });

  it("renders MaviRail with harness badges and agent filter input when threads exist", () => {
    const prevRecords = maviStore.records;
    try {
      maviStore.records = [
        {
          key: "t-codex",
          sessionId: null,
          title: "Audit IPC contract",
          target: { kind: "local", root: "/code/GitPulse" },
          mode: "ask",
          model: null,
          harnessId: "codex",
          backend: "codex",
          launcherId: null,
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 2,
          seenAt: 2,
          movedToTerminalAt: null,
        },
        {
          key: "t-agy",
          sessionId: null,
          title: "Wire ACP harness",
          target: { kind: "local", root: "/code/GitPulse" },
          mode: "ask",
          model: null,
          harnessId: "agy",
          backend: "acp",
          launcherId: null,
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 3,
          seenAt: 3,
          movedToTerminalAt: null,
        },
      ];

      const html = render(MaviRail, {
        props: { onNew: () => {}, onOpen: () => {} },
      }).body;

      expect(html).toContain("Filter threads by title or agent…");
      expect(html).toContain('data-testid="mavi-rail-harness-t-codex"');
      expect(html).toContain("Codex");
      expect(html).toContain('data-testid="mavi-rail-harness-t-agy"');
      expect(html).toContain("Antigravity");
    } finally {
      maviStore.records = prevRecords;
    }
  });

  it("renders MaviCustomizePopover with dynamic default agent options", () => {
    const html = render(MaviCustomizePopover, {
      props: { open: true },
    }).body;
    expect(html).toContain("Default agent");
    expect(html).toContain("Claude Code");
    expect(html).toContain("Codex");
    expect(html).toContain("Antigravity");
  });
});
