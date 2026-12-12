import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { writable } from "svelte/store";

const mockRepoPath = vi.hoisted(() => ({ current: "/repos/payments" as string | null }));
vi.mock("../../stores/repoStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../stores/repoStore")>();
  const pathStore = writable<string | null>(mockRepoPath.current);
  const stateStore = writable({
    currentPath: "/repos/payments",
    terminalOpen: false,
    openTabs: [
      {
        id: "t1",
        path: "/repos/payments",
        name: "payments",
        open: true,
        terminalOpen: false,
      },
    ],
    activeTabId: "t1",
  });
  return {
    ...actual,
    currentRepoPath: pathStore,
    repoStore: {
      ...actual.repoStore,
      subscribe: stateStore.subscribe,
      currentPath: pathStore,
    },
  };
});

import MaviNewThread from "./MaviNewThread.svelte";
import TerminalPill from "../TerminalPill.svelte";
import { sessionPreflight, type SessionPreflight } from "../../stores/sessionPreflight.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

function makePreflight(overrides: Partial<SessionPreflight> = {}): SessionPreflight {
  return {
    repo_path: "/repos/payments",
    trusted: false,
    trust: {
      path: "/repos/payments",
      git_dir: "/repos/payments/.git",
      common_dir: "/repos/payments/.git",
      identity: "payments",
      scope: "inert",
      worktrees: 1,
    },
    launchers: [
      {
        id: "claude",
        label: "Claude Code",
        backend: "claude",
        binary: "claude",
        installed: false,
        reason: "claude not found on PATH",
      },
      {
        id: "codex",
        label: "Codex",
        backend: "codex",
        binary: "codex",
        installed: true,
        resolved_path: "/usr/local/bin/codex",
      },
      {
        id: "agy",
        label: "Antigravity",
        backend: "agy",
        binary: "agy",
        installed: false,
        reason: "agy not found on PATH",
      },
      {
        id: "acp:opencode",
        label: "OpenCode",
        backend: "acp",
        binary: "opencode",
        installed: true,
        resolved_path: "/usr/local/bin/opencode",
        launcher_id: "opencode",
      },
    ],
    recommended_id: "codex",
    ...overrides,
  };
}

beforeEach(() => {
  sessionPreflight.reset();
});

describe("MaviNewThread unified preflight", () => {
  it("compiles cleanly without Svelte warnings", () => {
    const { warnings } = compile(newThreadSource, {
      generate: "client",
      filename: "MaviNewThread.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders the untrusted readiness banner and Trust CTA when preflight reports untrusted", () => {
    vi.spyOn(sessionPreflight, "read").mockReturnValue({
      status: "ready",
      data: makePreflight({ trusted: false }),
      error: null,
      updatedAt: 1,
    });

    const html = render(MaviNewThread, { props: { onStarted: () => {} } }).body;
    expect(html).toContain('data-testid="mavi-preflight-banner"');
    expect(html).toContain('data-testid="mavi-preflight-trust-btn"');
    expect(html).toContain("Trust this repository");
    expect(html).toContain("Read-only repository");
    expect(html).toContain("Codex");
    expect(html).toContain("OpenCode");
  });

  it("renders missing-CLI switch CTA when repository is trusted but selected agent is missing", () => {
    vi.spyOn(sessionPreflight, "read").mockReturnValue({
      status: "ready",
      data: makePreflight({ trusted: true }),
      error: null,
      updatedAt: 1,
    });

    const html = render(MaviNewThread, { props: { onStarted: () => {}, initialAgent: "claude" } }).body;
    expect(html).toContain('data-testid="mavi-preflight-banner"');
    expect(html).toContain('data-testid="mavi-preflight-switch-btn"');
    expect(html).toContain("Switch to Codex");
    expect(html).not.toContain('data-testid="mavi-preflight-trust-btn"');
  });

  it("hides the readiness banner when repository is trusted and selected agent is installed", () => {
    vi.spyOn(sessionPreflight, "read").mockReturnValue({
      status: "ready",
      data: makePreflight({ trusted: true }),
      error: null,
      updatedAt: 1,
    });

    const html = render(MaviNewThread, { props: { onStarted: () => {}, initialAgent: "codex" } }).body;
    expect(html).not.toContain('data-testid="mavi-preflight-banner"');
  });

  it("retains reactive readIpcError fallback for repository_trust_required and passes backend/launcherId", () => {
    expect(newThreadSource).toContain("readIpcError(e)");
    expect(newThreadSource).toContain('"repository_trust_required"');
    expect(newThreadSource).toContain("backend: selectedBackend");
    expect(newThreadSource).toContain("launcherId: selectedLauncherId");
  });

  it("syncs TerminalPill with the same untrusted preflight state", () => {
    vi.spyOn(sessionPreflight, "read").mockReturnValue({
      status: "ready",
      data: makePreflight({ trusted: false }),
      error: null,
      updatedAt: 1,
    });

    const html = render(TerminalPill).body;
    expect(html).toContain("Untrusted");
    expect(html).toContain("2 agents installed");
  });
});
