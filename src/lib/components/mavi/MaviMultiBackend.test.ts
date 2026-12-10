import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviComposer from "./MaviComposer.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import { maviCapabilitiesFor } from "../../mavi/client";

describe("Mavi multi-backend capability gating", () => {
  it("exposes static capability flags for Claude, Codex, and ACP backends", () => {
    expect(maviCapabilitiesFor("claude")).toEqual({
      supports_ssh: true,
      supports_attachments: true,
      supports_live_mode_switch: true,
    });
    expect(maviCapabilitiesFor("codex")).toEqual({
      supports_ssh: false,
      supports_attachments: false,
      supports_live_mode_switch: false,
    });
    expect(maviCapabilitiesFor("acp")).toEqual({
      supports_ssh: false,
      supports_attachments: false,
      supports_live_mode_switch: false,
    });
  });

  it("disables attachments and shows capability helper text in MaviNewThread for Codex and ACP", () => {
    const codexHtml = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        initialAgent: "codex",
      },
    }).body;
    expect(codexHtml).toContain("Codex");
    expect(codexHtml).toContain('data-testid="mavi-start-capability-note"');
    expect(codexHtml).toContain("Codex runs locally and does not support attachments or live mode switching");
    expect(codexHtml).toMatch(/<button[^>]*disabled[^>]*aria-label="Attach files"/);

    const acpHtml = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        initialAgent: "acp",
        initialLauncherId: "gemini-acp",
      },
    }).body;
    expect(acpHtml).toContain("gemini-acp");
    expect(acpHtml).toContain('data-testid="mavi-start-capability-note"');
    expect(acpHtml).toMatch(/<button[^>]*disabled[^>]*aria-label="Attach files"/);
  });

  it("disables attachments and live mode switching with helper text in MaviComposer when unsupported", () => {
    const html = render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        mode: "edit",
        supportsAttachments: false,
        supportsLiveModeSwitch: false,
        backendLabel: "Codex",
        onChangeMode: vi.fn(async () => {}),
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-composer-capability-note"');
    expect(html).toContain("Codex does not support attachments or live mode switching.");
    expect(html).toMatch(/<button[^>]*disabled[^>]*aria-label="Attach files"/);
    expect(html).toMatch(/<button[^>]*disabled[^>]*data-testid="mavi-composer-mode-pill"/);
  });
});
