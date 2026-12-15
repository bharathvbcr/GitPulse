import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

describe("MaviNewThread backend capabilities and fail-closed selection", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(newThreadSource, {
      generate: "client",
      filename: "MaviNewThread.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders Claude, Codex, and ACP initial states and disables attachments for non-Claude backends", () => {
    const claudeHtml = render(MaviNewThread, {
      props: { onStarted: vi.fn(), initialAgent: "claude" },
    }).body;
    expect(claudeHtml).toContain("Claude Code");
    expect(claudeHtml).toContain('data-testid="mavi-start-attach-btn"');
    expect(claudeHtml).not.toMatch(/data-testid="mavi-start-attach-btn"[^>]*disabled/);

    const codexHtml = render(MaviNewThread, {
      props: { onStarted: vi.fn(), initialAgent: "codex" },
    }).body;
    expect(codexHtml).toContain("Codex");
    expect(codexHtml).toContain('data-testid="mavi-start-mode-pill"');
    expect(codexHtml).toMatch(/disabled=""[^>]*data-testid="mavi-start-attach-btn"|data-testid="mavi-start-attach-btn"[^>]*disabled/);

    const acpHtml = render(MaviNewThread, {
      props: { onStarted: vi.fn(), initialAgent: "acp", initialLauncherId: "goose-acp" },
    }).body;
    expect(acpHtml).toContain("ACP");
    expect(acpHtml).toContain('data-testid="mavi-start-mode-pill"');
    expect(acpHtml).toMatch(/disabled=""[^>]*data-testid="mavi-start-attach-btn"|data-testid="mavi-start-attach-btn"[^>]*disabled/);
  });

  it("loads cmd_mavi_capabilities on mount, forwards backend/launcherId, gates SSH/attachments, and fails loudly on unavailable backends", () => {
    expect(newThreadSource).toContain("maviClient\n      .capabilities()");
    expect(newThreadSource).toContain("backend: agent,");
    expect(newThreadSource).toContain('agent === "acp" ? { launcherId: selectedAcpProfile?.id ?? launcherId } : {}');
    expect(newThreadSource).toContain("if (selectedBackendUnavailableReason) {\n      error = selectedBackendUnavailableReason;\n      return;\n    }");
    expect(newThreadSource).toContain('data-testid="mavi-backend-unavailable"');
    expect(newThreadSource).toContain("disabled={!supportsSsh}");
    expect(newThreadSource).toContain("disabled={!supportsAttachments}");
    expect(newThreadSource).toContain('data-testid="mavi-agent-opt-codex"');
    expect(newThreadSource).toContain('data-testid="mavi-agent-opt-acp"');
  });
});
