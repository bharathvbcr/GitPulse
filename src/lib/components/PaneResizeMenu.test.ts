// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PaneResizeMenu from "./PaneResizeMenu.svelte";
import PaneResizePopover from "./PaneResizePopover.svelte";
import { paneSizePresets, stepPaneSize } from "../ui/paneHeight";

const base = {
  label: "Resize sidebar",
  value: 360,
  min: 264,
  max: 560,
  defaultValue: 360,
  step: 16,
  testid: "sidebar-resize",
  onChange: () => {},
};

const menu = (props: Record<string, unknown> = {}) =>
  render(PaneResizePopover, {
    props: { ...base, menuId: "m", trigger: undefined, unit: "px", onClose: () => {}, ...props },
  }).body;

const button = (body: string, text: string) =>
  body.match(/<button[^>]*>(?:(?!<\/button>)[\s\S])*<\/button>/g)?.find((html) => html.includes(text)) ?? "";

/** The `disabled` attribute on the button itself, not the word inside a class. */
const isDisabled = (html: string) => /\sdisabled(="")?[\s>]/.test(html.slice(0, html.indexOf(">") + 1));

describe("pane size steps and presets", () => {
  it("steps within the bounds and collapses to the minimum when the ceiling is below it", () => {
    expect(stepPaneSize(360, 1, 16, 264, 560)).toBe(376);
    expect(stepPaneSize(360, -1, 16, 264, 560)).toBe(344);
    expect(stepPaneSize(550, 1, 16, 264, 560)).toBe(560);
    expect(stepPaneSize(270, -1, 16, 264, 560)).toBe(264);
    expect(stepPaneSize(Number.NaN, 1, 16, 264, 560)).toBe(280);
    expect(stepPaneSize(300, 1, 16, 264, 200)).toBe(264);
  });

  it("offers compact, default and wide inside the bounds", () => {
    expect(paneSizePresets({ min: 264, max: 560, defaultValue: 360 }).map((p) => p.value)).toEqual([288, 360, 460]);
    expect(
      paneSizePresets({ min: 15, max: 85, defaultValue: 50, compactValue: 35, wideValue: 65 }).map((p) => p.value),
    ).toEqual([35, 50, 65]);
    expect(paneSizePresets({ min: 140, max: 180, defaultValue: 256 }).map((p) => p.value)).toEqual([150, 180, 180]);
  });
});

describe("pane resize menu", () => {
  it("is a named menu button that is closed until used", () => {
    const { body } = render(PaneResizeMenu, { props: { ...base, orientation: "horizontal" } });
    expect(body).toContain('aria-label="Resize sidebar"');
    expect(body).toContain('aria-haspopup="menu"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).not.toContain('role="menu"');
  });

  it("offers Smaller, Larger and the three sizes, marking the current one", () => {
    const body = menu();
    for (const text of ["Smaller", "Larger", "Compact", "Default", "Wide"]) expect(button(body, text)).not.toBe("");
    expect(isDisabled(button(body, "Smaller"))).toBe(false);
    expect(button(body, "Default")).toContain("lucide-check");
    expect(button(body, "Wide")).not.toContain("lucide-check");
  });

  it("disables the step that has nowhere to go", () => {
    expect(isDisabled(button(menu({ value: 264 }), "Smaller"))).toBe(true);
    expect(isDisabled(button(menu({ value: 560 }), "Larger"))).toBe(true);
  });

  it("names a reset by what it does rather than by a size it will not produce", () => {
    const body = menu({ onReset: () => {} });
    expect(button(body, "Equal shares")).not.toBe("");
    expect(button(body, "Default")).toBe("");
  });
});

describe("panes with a resize menu", () => {
  const read = (name: string) => readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");

  it.each([
    ["Sidebar", "sidebar-resize", "layoutStore.setWidth(next)"],
    ["CommitDetails", "commit-details-resize", "interfaceStore.setCommitPaneHeight(next)"],
    ["DiffFileRail", "diff-file-rail-resize", "onResize(next)"],
    ["TerminalPanel", "terminal-explorer-resize", "terminalExplorerSidebar.setWidth(next)"],
    ["TerminalPanel", "terminal-split-resize", "resizeBranch(splitRoot, held.branchId, ratio)"],
  ])("%s wires %s to the setter its drag handle uses", (file, testid, call) => {
    const source = read(file);
    const at = source.indexOf(`testid="${testid}"`);
    expect(at).toBeGreaterThan(-1);
    expect(source.slice(at, at + 300)).toContain(call);
  });
});
