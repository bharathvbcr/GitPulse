import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

describe("MaviNewThread multi-backend support", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(newThreadSource, {
      generate: "client",
      filename: "MaviNewThread.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders Claude, Codex, and ACP modes and disables SSH/attachments for Codex and ACP", () => {
    const claudeHtml = render(MaviNewThread, {
      props: {
        initialAgent: "claude",
        onStarted: vi.fn(),
      },
    }).body;
    expect(claudeHtml).toContain("Claude Code");
    expect(claudeHtml).toContain('aria-label="Attach files"');
    expect(claudeHtml).not.toContain('disabled="" data-testid="mavi-start-attach-btn"');

    const codexHtml = render(MaviNewThread, {
      props: {
        initialAgent: "codex",
        onStarted: vi.fn(),
      },
    }).body;
    expect(codexHtml).toContain("Codex");
    expect(codexHtml).not.toContain("On an SSH host");
    expect(codexHtml).toContain('disabled="" data-testid="mavi-start-attach-btn"');

    const acpHtml = render(MaviNewThread, {
      props: {
        initialAgent: "acp",
        onStarted: vi.fn(),
      },
    }).body;
    expect(acpHtml).toContain("ACP");
    expect(acpHtml).not.toContain("On an SSH host");
    expect(acpHtml).toContain('disabled="" data-testid="mavi-start-attach-btn"');
    expect(acpHtml).toContain("Select a configured ACP custom launcher profile");
  });

  it("wires Codex saved defaults without calling loadAgentModels('codex') and passes backend/launcherId to maviStore.create", () => {
    expect(newThreadSource).toContain('modelChoiceOf($agentDefaultsStore.defaults, "codex")');
    expect(newThreadSource).not.toContain('loadAgentModels("codex")');
    expect(newThreadSource).toContain("listCustomLaunchers()");
    expect(newThreadSource).toContain('mode === "acp"');
    expect(newThreadSource).toContain("backend: agent,");
    expect(newThreadSource).toContain('launcherId: agent === "acp" ? selectedLauncherId : undefined');
    expect(newThreadSource).toContain("gitpulse/mavi-");
  });

  it("invokes cmd_mavi_start via maviClient.start with backend codex and backend acp + launcherId", async () => {
    vi.resetModules();
    const calls: { cmd: string; payload: unknown }[] = [];
    vi.doMock("@tauri-apps/api/core", () => ({
      invoke: vi.fn(async (cmd: string, payload?: unknown) => {
        calls.push({ cmd, payload });
        return {
          id: "mavi-1",
          backend: (payload as { request?: { backend?: string } })?.request?.backend ?? "claude",
          target: { kind: "local", root: "/repo" },
          mode: "ask",
          model: null,
          phase: "ready",
          conversation_id: null,
          pending: 0,
          turns: 0,
          cost_usd: 0,
          touched: [],
          background_tasks: 0,
          started_at_ms: 1,
          last_activity_ms: 1,
          exit: null,
          exit_ok: true,
          last_turn: null,
        };
      }),
    }));
    const { maviClient } = await import("../../mavi/client");

    await maviClient.start({
      repoPath: "/repo",
      mode: "ask",
      backend: "codex",
      model: "o3",
    });
    expect(calls.at(-1)).toEqual({
      cmd: "cmd_mavi_start",
      payload: {
        request: {
          repoPath: "/repo",
          mode: "ask",
          backend: "codex",
          model: "o3",
        },
      },
    });

    await maviClient.start({
      repoPath: "/repo",
      mode: "ask",
      backend: "acp",
      launcherId: "goose-acp",
    });
    expect(calls.at(-1)).toEqual({
      cmd: "cmd_mavi_start",
      payload: {
        request: {
          repoPath: "/repo",
          mode: "ask",
          backend: "acp",
          launcherId: "goose-acp",
        },
      },
    });
    vi.doUnmock("@tauri-apps/api/core");
  });
});
