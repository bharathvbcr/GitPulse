import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TerminalPillMenu from "./TerminalPillMenu.svelte";
import type { TerminalPillView } from "../terminal/terminalPill";

const source = readFileSync(new URL("./TerminalPillMenu.svelte", import.meta.url), "utf8");

function emptyPillView(): TerminalPillView {
  return {
    sessions: [],
    total: 0,
    attentionCount: 0,
    runningCount: 0,
    activeCount: 0,
    highlightedLauncher: null,
    tone: "neutral",
    summaryLabel: "Terminal",
  } as unknown as TerminalPillView;
}

describe("TerminalPillMenu", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "TerminalPillMenu.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("replaces the inline Mavi thread list with a single Open Mavi shortcut", () => {
    expect(source).toContain('data-testid="terminal-pill-open-mavi"');
    expect(source).toContain("Open Mavi");
    expect(source).not.toContain("{#each maviLive");
  });

  it("omits the Open Mavi shortcut when no Mavi threads are active", () => {
    const { body } = render(TerminalPillMenu, {
      props: {
        pillEl: null,
        terminalPill: emptyPillView(),
        onSearchFocused: () => {},
        onPointerEnter: () => {},
        onPointerLeave: () => {},
        onFocusIn: () => {},
        onFocusOut: () => {},
        onClose: () => {},
        onToggleDock: () => {},
        onActivity: () => {},
        onBuildQueue: () => {},
        onLaunchingChange: () => {},
      },
    });

    expect(body).not.toContain('data-testid="terminal-pill-open-mavi"');
  });
});
