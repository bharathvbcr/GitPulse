import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RunSpendBadge from "./RunSpendBadge.svelte";
import PolicyActivity from "./PolicyActivity.svelte";
import CodeStackViewer from "./CodeStackViewer.svelte";
import StatusBar from "./StatusBar.svelte";
import { TERMINAL_AGENT_SCROLLBACK_DEFAULT, TERMINAL_SCROLLBACK_DEFAULT } from "../terminal/viewControls";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

describe("Wave-2 Power Ergonomics UI wiring", () => {
  it("renders RunSpendBadge with exact tokens, spend, and latest-turn context formatting", () => {
    const { body } = render(RunSpendBadge, {
      props: {
        repoPath: "/repo",
        sessionIds: ["run-1", "pty-1"],
        initialSummary: {
          session_ids: ["run-1", "pty-1"],
          model: "claude-sonnet-4",
          pricing_source: "models.dev_baseline",
          input_tokens: 100_000,
          output_tokens: 20_000,
          cache_read_tokens: 60_000,
          cache_creation_tokens: 10_000,
          responses: 4,
          cost_usd: 0.6555,
          cost_nano_usd: 655_500_000,
          last_turn_context_tokens: 170_000,
          session_cap_usd: 5.0,
          session_tripped: false,
        },
      },
    });
    expect(body).toContain('data-testid="agent-activity-spend-hud"');
    expect(body).toContain("190.0k tok");
    expect(body).toContain("$0.66");
    expect(body).toContain("85% ctx");
    expect(body).toContain('data-tone="warn"');
  });

  it("mounts LiveSpendHud in StatusBar and TerminalPanel, and RunSpendBadge in RunActivity", () => {
    const statusBody = render(StatusBar, { props: {} }).body;
    expect(statusBody).toContain('data-testid="statusbar-spend-hud"');
    expect(read("TerminalPanel.svelte")).toContain('<LiveSpendHud variant="terminal"');
    const runActivitySrc = read("RunActivity.svelte");
    expect(runActivitySrc).toContain("<RunSpendBadge");
    expect(runActivitySrc).toContain("repoPath={run.cwd}");
    expect(runActivitySrc).toContain("sessionIds={runSessionIds(run)}");
    expect(runActivitySrc).not.toContain("<LiveSpendHud");
  });

  it("renders Policy dry-run simulator and grant modal trigger in PolicyActivity", () => {
    const { body } = render(PolicyActivity, { props: { open: true } });
    expect(body).toContain('data-testid="policy-simulator-card"');
    expect(body).toContain('data-testid="policy-dry-run-form"');
    expect(body).toContain('data-testid="policy-dry-run-input"');
    expect(body).toContain('data-testid="policy-open-grant-modal"');
    // The grant modal is the shared Dialog, which stamps the test id itself.
    expect(read("PolicyActivity.svelte")).toContain('<Dialog bind:open={grantModalOpen} size="md" testid="policy-grant-modal">');
    expect(read("Dialog.svelte")).toContain("data-testid={testid}");
  });

  it("renders Submit / Sync Stack button and preview wiring in CodeStackViewer", () => {
    const { body } = render(CodeStackViewer);
    expect(body).toContain('data-testid="stack-submit-sync-btn"');
    const src = read("CodeStackViewer.svelte");
    expect(src).toContain('data-testid="stack-submit-preview"');
    expect(src).toContain('data-testid="stack-submit-execute-btn"');
    expect(src).toContain("planStackPrChain");
    expect(src).toContain("buildStackNavigationTable");
  });

  it("wires Split Recipes, Broadcast Input warning banner, and raised agent scrollback cap", () => {
    const panel = read("TerminalPanel.svelte");
    const session = read("TerminalSession.svelte");
    expect(panel).toContain('data-testid="terminal-broadcast-toggle"');
    expect(panel).toContain('data-testid="terminal-broadcast-banner"');
    expect(panel).toContain('data-testid="terminal-recipes-btn"');
    expect(panel).toContain('data-testid="terminal-recipes-menu"');
    expect(panel).toContain("receiveBroadcastIntent");
    expect(panel).toContain("dispatchBroadcastIntent");
    expect(session).toContain("export function receiveBroadcastIntent");
    expect(TERMINAL_AGENT_SCROLLBACK_DEFAULT).toBe(4000);
    expect(TERMINAL_AGENT_SCROLLBACK_DEFAULT).toBeLessThan(TERMINAL_SCROLLBACK_DEFAULT);
  });
});
