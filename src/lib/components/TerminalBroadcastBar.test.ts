import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TerminalBroadcastBar from "./TerminalBroadcastBar.svelte";
import { resolveBroadcastState } from "../terminal/broadcastInput";
import type { SplitNode } from "../terminal/splitTree";
import type { TerminalTab } from "../terminal/tabs";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

const tabs: TerminalTab[] = [
  { id: "shell-1", launcher: "shell", title: null, name: "Shell 1", userNamed: true },
  { id: "shell-2", launcher: "shell", title: null, name: "Shell 2", userNamed: true },
  { id: "claude-1", launcher: "claude", title: null, name: "Claude", userNamed: true },
];

const splitRoot: SplitNode = {
  kind: "branch",
  id: "b-1",
  direction: "row",
  ratio: 0.5,
  a: { kind: "leaf", paneId: "shell-1" },
  b: {
    kind: "branch",
    id: "b-2",
    direction: "col",
    ratio: 0.5,
    a: { kind: "leaf", paneId: "shell-2" },
    b: { kind: "leaf", paneId: "claude-1" },
  },
};

const noopHandlers = {
  onTogglePane: () => {},
  onSelectAllVisible: () => {},
  onClearAllVisible: () => {},
  onDispatchText: () => ({ sentIds: [], failures: [] }),
  onDispatchSignal: () => ({ sentIds: [], failures: [] }),
  onClose: () => {},
};

describe("TerminalBroadcastBar rendering", () => {
  it("renders per-pane visible target toggles, input field, newline toggle, and Ctrl+C action", () => {
    const state = resolveBroadcastState({
      splitRoot,
      activeId: "shell-1",
      zoomedPaneId: null,
      tabs,
      excludedIds: new Set(["claude-1"]),
    });

    const { body } = render(TerminalBroadcastBar, {
      props: { state, ...noopHandlers },
    });

    expect(body).toContain("Broadcast to 2 of 3 visible");
    expect(body).toContain('data-testid="terminal-broadcast-input"');
    expect(body).toContain('data-testid="terminal-broadcast-newline-toggle"');
    expect(body).toContain('data-testid="terminal-broadcast-send"');
    expect(body).toContain('data-testid="terminal-broadcast-ctrl-c"');
    expect(body).toContain('data-pane-id="shell-1"');
    expect(body).toContain('data-pane-id="shell-2"');
    expect(body).toContain('data-pane-id="claude-1"');
    expect(body).toContain("(claude)");
  });

  it("renders paused status and disabled hidden pane indicators when zoomed", () => {
    const state = resolveBroadcastState({
      splitRoot,
      activeId: "shell-1",
      zoomedPaneId: "shell-1",
      tabs,
      excludedIds: new Set(),
    });

    const { body } = render(TerminalBroadcastBar, {
      props: { state, ...noopHandlers },
    });

    expect(body).toContain("Broadcast paused while zoomed");
    expect(body).toContain('data-testid="terminal-broadcast-target-hidden"');
    expect(body).toContain('data-hidden="true"');
    expect(body).toContain("2 hidden");
  });

  it("renders clear refusal feedback when an unbracketed pane rejects a multi-line paste", () => {
    const state = resolveBroadcastState({
      splitRoot,
      activeId: "shell-1",
      zoomedPaneId: null,
      tabs,
      excludedIds: new Set(),
    });

    const { body } = render(TerminalBroadcastBar, {
      props: {
        state,
        ...noopHandlers,
        initialFeedback: {
          tone: "warn",
          message: "Sent to 2 panes; refused on Shell 2: This session is not in bracketed-paste mode.",
        },
      },
    });

    expect(body).toContain('data-testid="terminal-broadcast-feedback"');
    expect(body).toContain('role="alert"');
    expect(body).toContain("not in bracketed-paste mode");
  });
});

describe("Implicit PTY mirroring removal contracts", () => {
  it("never mirrors onData or onBinary events from TerminalSession to sibling panes", () => {
    const session = read("TerminalSession.svelte");
    const panel = read("TerminalPanel.svelte");

    expect(session).not.toContain("onPtyInput");
    expect(panel).not.toContain("onPtyInput");
    expect(panel).not.toContain("handlePanePtyInput");
  });

  it("mounts the broadcast input bar inside the notices overlay layer (no PTY resize churn)", () => {
    const panel = read("TerminalPanel.svelte");
    const noticesStart = panel.indexOf('data-terminal-overlay="notices"');
    const bodyStart = panel.indexOf('class="flex-1 min-h-0 min-w-0 flex overflow-hidden" class:hidden={mode !== "shell"}');
    const bannerAt = panel.indexOf('data-testid="terminal-broadcast-banner"');

    expect(noticesStart).toBeGreaterThan(-1);
    expect(bannerAt).toBeGreaterThan(noticesStart);
    expect(bannerAt).toBeLessThan(bodyStart);
    expect(panel).toContain("<TerminalBroadcastBar");
  });
});
