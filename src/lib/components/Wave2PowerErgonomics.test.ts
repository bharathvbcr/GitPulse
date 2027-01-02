// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LiveSpendHud from "./LiveSpendHud.svelte";
import PolicyActivity from "./PolicyActivity.svelte";
import CodeStackViewer from "./CodeStackViewer.svelte";
import { loadLiveSpendHud } from "./lazyLoaders";
import { preloadMountForTests } from "./LazyMount.svelte";
import StatusBar from "./StatusBar.svelte";
import { TERMINAL_AGENT_SCROLLBACK_DEFAULT, TERMINAL_SCROLLBACK_DEFAULT } from "../terminal/viewControls";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

describe("Wave-2 Power Ergonomics UI wiring", () => {
  it("renders LiveSpendHud with tokens, spend, and context formatting", () => {
    const { body } = render(LiveSpendHud, {
      props: {
        variant: "run",
        repoPath: "/repo",
        runTokens: {
          input: 100_000,
          output: 20_000,
          cacheRead: 60_000,
          cacheCreation: 10_000,
          total: 190_000,
          responses: 4,
        },
        model: "claude-sonnet-4",
      },
    });
    expect(body).toContain('data-testid="agent-activity-spend-hud"');
    expect(body).toContain("190.0k tok");
    expect(body).toContain("85% ctx");
    expect(body).toContain('data-tone="warn"');
  });

  it("mounts LiveSpendHud in StatusBar, TerminalPanel, and RunActivity", async () => {
    // The status bar loads the pill as its own chunk; draw it as the app does once that has landed.
    await preloadMountForTests(loadLiveSpendHud);
    const statusBody = render(StatusBar, { props: {} }).body;
    expect(statusBody).toContain('data-testid="statusbar-spend-hud"');
    expect(read("TerminalPanel.svelte")).toContain('<LiveSpendHud variant="terminal"');
    const runActivity = read("RunActivity.svelte");
    expect(runActivity).toContain('<LiveSpendHud variant="run"');
    // One run's HUD reads the run's own checkout and counts only its sessions.
    expect(runActivity).toContain("repoPath={run.cwd}");
    expect(runActivity).toContain("sessionIds={runSessionIds(run)}");
  });

  it("renders Policy dry-run simulator and grant modal trigger in PolicyActivity", () => {
    const { body } = render(PolicyActivity, { props: { open: true } });
    expect(body).toContain('data-testid="policy-simulator-card"');
    expect(body).toContain('data-testid="policy-dry-run-form"');
    expect(body).toContain('data-testid="policy-dry-run-input"');
    expect(body).toContain('data-testid="policy-open-grant-modal"');
    expect(read("PolicyActivity.svelte")).toContain('data-testid="policy-grant-modal"');
  });

  it("renders Submit / Sync Stack button and preview wiring in CodeStackViewer", () => {
    const { body } = render(CodeStackViewer);
    expect(body).toContain('data-testid="stack-submit-sync-btn"');
    const src = read("CodeStackViewer.svelte");
    expect(src).toContain('data-testid="stack-submit-preview"');
    expect(src).toContain('data-testid="stack-submit-execute-btn"');
    expect(src).toContain("planStackPrChain");
    expect(src).toContain("stackCreateAction(plan, item, created, {");
  });

  it("wires Split Recipes, Broadcast Input warning banner, and raised agent scrollback cap", () => {
    const panel = read("TerminalPanel.svelte");
    const session = read("TerminalSession.svelte");
    expect(panel).toContain('data-testid="terminal-broadcast-toggle"');
    expect(panel).toContain('data-testid="terminal-broadcast-banner"');
    expect(panel).toContain('data-testid="terminal-recipes-btn"');
    expect(panel).toContain('data-testid="terminal-recipes-menu"');
    expect(panel).toContain("sendRawInput");
    expect(session).toContain("export function sendRawInput");
    expect(TERMINAL_AGENT_SCROLLBACK_DEFAULT).toBe(4000);
    expect(TERMINAL_AGENT_SCROLLBACK_DEFAULT).toBeLessThan(TERMINAL_SCROLLBACK_DEFAULT);
  });
});
