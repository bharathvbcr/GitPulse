// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const session = readFileSync(join(here, "TerminalSession.svelte"), "utf8");
const panel = readFileSync(join(here, "TerminalPanel.svelte"), "utf8");

/**
 * A row in the column above a grid changes the grid's height, and every height
 * change is a PTY resize (SIGWINCH): a full-screen program repaints everything.
 * What appears and retracts must float over the grid instead. The browser
 * harness (`harness/terminal.html`, "rows over the grid") measures the same
 * thing on the real components; these keep the structure from drifting back.
 */
describe("TerminalSession: transient rows do not take height from the grid", () => {
  const template = session.slice(session.indexOf('<div class="h-full w-full flex flex-col min-h-0 min-w-0">'));
  const overlayStart = template.indexOf("data-terminal-overlays");
  const gridWrapper = template.indexOf('<div class="flex-1 min-h-0 relative p-2">');
  const gridStart = template.indexOf("bind:this={container}");
  const statusRow = template.indexOf("data-terminal-status");

  it("has an overlay layer inside the grid's own box, after the grid", () => {
    expect(overlayStart).toBeGreaterThan(gridStart);
    expect(gridWrapper).toBeGreaterThan(-1);
    expect(gridWrapper).toBeLessThan(gridStart);
    expect(template.slice(overlayStart - 120, overlayStart + 260)).toContain("pointer-events-none");
    expect(template.slice(overlayStart - 120, overlayStart + 260)).toContain("absolute");
  });

  it("puts the warning, the stalled-input note and the find bar in that layer, and nowhere in the column", () => {
    for (const marker of ["{#if warning}", "{#if slowInput}", "{#if findOpen}"]) {
      expect(template.split(marker)).toHaveLength(2);
      const at = template.indexOf(marker);
      expect(at, marker).toBeGreaterThan(overlayStart);
      expect(at, marker).toBeLessThan(statusRow);
    }
  });

  it("leaves no conditional row between the announcer and the grid", () => {
    const between = template.slice(template.indexOf("data-terminal-announcer"), gridWrapper);
    expect(between).not.toMatch(/\{#if/);
  });

  it("keeps the find bar a search landmark and the notes live regions", () => {
    expect(template).toContain('role="search" aria-label="Find in terminal"');
    expect(template.slice(template.indexOf("{#if warning}"), template.indexOf("{#if slowInput}"))).toContain('role="status"');
  });
});

describe("TerminalPanel: notices and popovers float over the panes", () => {
  const body = panel.indexOf('class="flex-1 min-h-0 min-w-0 flex overflow-hidden" class:hidden={mode !== "shell"}');
  const header = panel.indexOf('data-terminal-overlay="header"');
  const notices = panel.indexOf('data-terminal-overlay="notices"');

  it("has a zero-height anchor under the header and another before the panes", () => {
    expect(header).toBeGreaterThan(-1);
    expect(notices).toBeGreaterThan(header);
    expect(notices).toBeLessThan(body);
    expect(panel.slice(header - 120, header + 40)).toContain("relative h-0 shrink-0");
    expect(panel.slice(notices - 120, notices + 40)).toContain("relative h-0 shrink-0");
  });

  it("renders every transient row inside an anchor, none in the column", () => {
    const marked = [
      ["{#if sessionListOpen}", header, notices],
      ["{#if trayEntries.length > 0}", notices, body],
      ['data-testid="terminal-waiting-for-capacity"', notices, body],
      ['data-testid="terminal-protection-notice"', notices, body],
      ['data-testid="terminal-session-error"', notices, body],
      ['data-testid="terminal-session-ledger-banner"', notices, body],
      ['aria-label="Find terminal session"', notices, body],
      ['aria-label="Terminal tab name"', notices, body],
    ] as const;
    for (const [marker, from, to] of marked) {
      const at = panel.indexOf(marker);
      expect(at, marker).toBeGreaterThan(from);
      expect(at, marker).toBeLessThan(to);
    }
  });

  it("never lets the wrapper swallow pointer events meant for the terminal", () => {
    expect(panel.slice(notices, notices + 400)).toContain("pointer-events-none");
    expect(panel.slice(notices, notices + 400)).toContain("*:pointer-events-auto");
  });
});

describe("overlays never trap content", () => {
  it("lets the owner dismiss the capacity notice, which has no other end while the strip is full", () => {
    const at = panel.indexOf("terminal-waiting-for-capacity");
    const block = panel.slice(at, panel.indexOf("{#if protectionNotice}", at));
    expect(block).toContain("capacityDismissedFor");
    expect(block).toContain(`aria-label="Dismiss"`);
  });

  it("scrolls a find match out from under the find bar after every search", () => {
    const body = session.slice(session.indexOf("function runFind("), session.indexOf("function handleFindKey"));
    expect(body).toContain("clearMatchFromFindBar()");
    expect(session).toContain("linesToClearOverlay(");
  });
});
