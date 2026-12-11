import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const listCustomLaunchersMock = vi.hoisted(() => vi.fn(async () => []));

vi.mock("../../settings/platformOps", () => ({
  listCustomLaunchers: listCustomLaunchersMock,
}));

import MaviNewThread from "./MaviNewThread.svelte";
import MaviCustomizePopover from "./MaviCustomizePopover.svelte";
import { maviPrefs } from "../../mavi/prefs.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const customizeSource = readFileSync(new URL("./MaviCustomizePopover.svelte", import.meta.url), "utf8");

describe("Mavi multi-backend toggle gating", () => {
  beforeEach(() => {
    listCustomLaunchersMock.mockClear();
    maviPrefs.reset();
  });

  it("compiles MaviNewThread and MaviCustomizePopover cleanly without warnings", () => {
    const newThreadCompiled = compile(newThreadSource, { generate: "client", filename: "MaviNewThread.svelte" });
    expect(newThreadCompiled.warnings).toEqual([]);
    const customizeCompiled = compile(customizeSource, {
      generate: "client",
      filename: "MaviCustomizePopover.svelte",
    });
    expect(customizeCompiled.warnings).toEqual([]);
  });

  it("defaults enableMultiBackend to false, hides Codex/ACP, and makes zero listCustomLaunchers calls", () => {
    expect(maviPrefs.enableMultiBackend).toBe(false);
    const html = render(MaviNewThread, {
      props: { onStarted: () => {} },
    }).body;

    expect(html).toContain("Claude Code");
    expect(html).not.toContain('data-testid="mavi-agent-codex"');
    expect(html).not.toContain('data-testid="mavi-agent-acp"');
    expect(listCustomLaunchersMock).not.toHaveBeenCalled();
  });

  it("exposes the flat multi-backend toggle in MaviCustomizePopover", () => {
    const html = render(MaviCustomizePopover, {
      props: { open: true },
    }).body;

    expect(html).toContain("Enable Codex &amp; ACP backends");
    expect(html).toContain('aria-checked="false"');

    maviPrefs.enableMultiBackend = true;
    const htmlOn = render(MaviCustomizePopover, {
      props: { open: true },
    }).body;
    expect(htmlOn).toContain("Enable Codex &amp; ACP backends");
  });

  it("gates Codex/ACP UI and custom launcher IPC behind maviPrefs.enableMultiBackend and enforces local-only target", () => {
    expect(newThreadSource).toContain("{#if maviPrefs.enableMultiBackend}");
    expect(newThreadSource).toContain("if (!maviPrefs.enableMultiBackend) return;");
    expect(newThreadSource).toContain('disabled={agent !== "claude"}');
    expect(newThreadSource).toContain("Codex requires a local worktree");
    expect(newThreadSource).toContain("ACP requires a local worktree");
    expect(newThreadSource).toContain('backend: agent === "codex" || agent === "acp" ? agent : undefined');
    expect(newThreadSource).toContain('launcherId: agent === "acp" ? acpLauncherId.trim() : undefined');
  });
});
