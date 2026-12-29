// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DockConsoleSection, { type ConsoleExecutionEntry } from "./DockConsoleSection.svelte";
import { failedCollisionScan } from "../insights/collisionScan";
import type { CollisionRisk } from "../insights/types";
import type { PolicyVerdict } from "../stores/harnessStore";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "DockConsoleSection.svelte"), "utf8");
const panelSource = readFileSync(join(here, "TerminalPanel.svelte"), "utf8");

function makeVerdict(status: PolicyVerdict["status"], reason = ""): PolicyVerdict {
  return {
    status,
    checked: true,
    target: "git",
    rule: "test-rule",
    severity: "info",
    reason,
    demoted: "",
    grant_id: "",
    granted_by: "",
    widened: "",
    degraded: [],
    task_id: "",
    detail: reason,
    detail_code: "",
  };
}

function renderSection(over: Record<string, unknown> = {}) {
  return render(DockConsoleSection, {
    props: {
      repoPath: "/work/gitpulse",
      visible: true,
      executions: [],
      history: [],
      running: false,
      discardedExecutions: 0,
      copiedId: null,
      commandInput: "",
      validationError: null,
      collision: null,
      conflictedCount: 0,
      onExecute: vi.fn(),
      onCopyOutput: vi.fn(),
      onOpenInShell: vi.fn(),
      onOpenSnippetSplit: vi.fn(),
      onOpenInCodeView: vi.fn(),
      onAskMavi: vi.fn(),
      ...over,
    },
  }).body;
}

describe("DockConsoleSection SSR & contracts", () => {
  it("renders live context bar, suggestions deck, and smart input bar when empty", () => {
    const body = renderSection();
    expect(body).toContain('data-testid="dock-console-context-bar"');
    expect(body).toContain('data-testid="dock-console-toggle-catalog"');
    expect(body).toContain('aria-pressed="false"');
    expect(body).toContain('data-testid="dock-console-refresh-context"');
    expect(body).toContain('data-testid="dock-console-suggestions"');
    expect(body).toContain('data-testid="dock-console-suggestions-search"');
    for (const cat of ["recommended", "scripts", "git", "verify", "pinned", "history"]) {
      expect(body).toContain(`data-testid="dock-console-category-${cat}"`);
    }
    expect(body).toContain('data-testid="dock-console-suggestion-card"');
    expect(body).not.toContain('data-testid="dock-console-next-strip"');
    expect(body).toContain('aria-label="Console command"');
    expect(body).toContain('data-testid="dock-console-timeout"');
    expect(body).toMatch(/<option value="600"[^>]*selected/);
  });

  it("degrades gracefully when repoPath is null and context is unavailable", () => {
    const body = renderSection({ repoPath: null });
    expect(body).toContain('data-testid="dock-console-context-bar"');
    expect(body).toContain('data-testid="dock-console-suggestions"');
    expect(body).toContain("git status --short");
  });

  it("surfaces conflict and collision context chips and prioritized suggestions", () => {
    const collision: CollisionRisk = {
      ok: true,
      error: "",
      overlapping_files: 2,
      worktrees_involved: 2,
      scanned_worktrees: 2,
      unscanned_worktrees: 0,
      failed_worktrees: 0,
      truncated: false,
      items: [],
      shared_worktree_files: 1,
      shared_worktrees: [],
      sessions_ok: true,
      sessions_error: "",
    };
    const body = renderSection({ conflictedCount: 3, collision });
    expect(body).toContain('data-testid="dock-console-ctx-conflicts"');
    expect(body).toContain("3 conflicted");
    expect(body).toContain('data-testid="dock-console-ctx-collision"');
    expect(body).toContain("3 overlapping");
    // The scan did not read every worktree: the count is a floor, as in the header.
    const partial = renderSection({ collision: { ...collision, unscanned_worktrees: 4, truncated: true } });
    expect(partial).toContain("3+ overlapping");
    expect(partial).toContain("at least 2 overlapping files across worktrees");
    expect(body).toContain("git diff --name-only --diff-filter=U");

    // Nothing found, but not everything read, or nothing at all: not clear either.
    const none = { ...collision, overlapping_files: 0, shared_worktree_files: 0 };
    const chip = 'data-testid="dock-console-ctx-collision-unverified"';
    const short = renderSection({ collision: { ...none, unscanned_worktrees: 4, truncated: true } });
    expect(short).toContain(chip);
    expect(short).toContain("Collisions unverified");
    expect(short).toContain("worktrees checked");
    const failed = renderSection({ collision: failedCollisionScan("the scan did not start") });
    expect(failed).toContain(chip);
    expect(failed).toContain("the scan did not start");
    expect(renderSection({ collision: none })).not.toContain("dock-console-ctx-collision");
    expect(partial).not.toContain(chip);
  });

  it("preserves exact execution card copy, status chips, truncation reasons, and renders post-run next strip", () => {
    const executions: ConsoleExecutionEntry[] = [
      {
        id: "e-run",
        command: "git status",
        timestamp: 1,
        running: true,
      },
      {
        id: "e-ok-trunc-noreason",
        command: "git status --short",
        timestamp: 2,
        running: false,
        result: {
          command: "git status --short",
          gated: true,
          policy: makeVerdict("allowed"),
          timed_out: false,
          cancelled: false,
          exit_code: 0,
          stdout_tail: "On branch main",
          stderr_tail: "",
          truncated: true,
          truncation_reason: null,
          duration_ms: 42,
        },
      },
      {
        id: "e-fail-reason",
        command: "cargo check",
        timestamp: 3,
        running: false,
        result: {
          command: "cargo check",
          gated: false,
          policy: null,
          timed_out: false,
          cancelled: false,
          exit_code: 2,
          stdout_tail: "",
          stderr_tail: "error[E0308]: mismatched types\n  --> src/lib/demo.ts:14:5",
          truncated: true,
          truncation_reason: "the stream was not read to the end",
          duration_ms: 1250,
        },
      },
      {
        id: "e-timeout",
        command: "cargo test",
        timestamp: 4,
        running: false,
        result: {
          command: "cargo test",
          gated: false,
          policy: null,
          timed_out: true,
          cancelled: false,
          exit_code: null,
          stdout_tail: "",
          stderr_tail: "",
          truncated: false,
          truncation_reason: null,
          duration_ms: 600_000,
        },
      },
      {
        id: "e-err",
        command: "missing-bin",
        timestamp: 5,
        running: false,
        error: "missing-bin: command not found",
      },
    ];

    const body = renderSection({ executions });

    // Catalog collapses once executions exist; compact Next strip appears above input
    expect(body).not.toContain('data-testid="dock-console-suggestions"');
    expect(body).toContain('data-testid="dock-console-next-strip"');
    expect(body).toContain('data-testid="dock-console-next-chip"');

    // Exact execution card copy contracts
    expect(body).toContain("Running…");
    expect(body).toContain("Manvi: allowed");
    expect(body).toContain("not gate-checked");
    expect(body).toContain("exit 0");
    expect(body).toContain("exit 2");
    expect(body).toContain("timed out");
    expect(body).toContain("failed");
    expect(body).toContain("[Output is incomplete: reason unavailable]");
    expect(body).toContain("[Output is incomplete: the stream was not read to the end]");
    expect(body).toContain('aria-label="Copy command and output"');

    // Enhanced execution card actions & diagnostics
    expect(body).toContain('data-testid="dock-console-rerun"');
    expect(body).toContain('data-testid="dock-console-load-entry"');
    expect(body).toContain('data-testid="dock-console-pin-entry"');
    expect(body).toContain('data-testid="dock-console-entry-shell"');
    expect(body).toContain('data-testid="dock-console-entry-split"');
    expect(body).toContain('data-testid="dock-console-diagnostics"');
    expect(body).toContain('data-testid="dock-console-file-ref"');
    expect(body).toContain("src/lib/demo.ts:14");
    expect(body).toContain('data-testid="dock-console-ask-mavi"');
    expect(body).toContain("Ask in Manvi chat");
    expect(body).toContain('data-testid="dock-console-retry-longer"');
    expect(body).toContain("Try again (15m)");
    expect(body).toContain('data-testid="dock-console-followup"');
  });

  it("shows Open in Shell escape hatch only when validationError is a shell syntax refusal", () => {
    const shellErrBody = renderSection({
      commandInput: "git log | head",
      validationError:
        '"|" is shell syntax; Waylode runs one command at a time without a shell. Run the steps separately.',
    });
    expect(shellErrBody).toContain('data-testid="dock-console-error-open-shell"');
    expect(shellErrBody).toContain("Open in Shell");

    const plainErrBody = renderSection({
      commandInput: "",
      validationError: "Type a command first.",
    });
    expect(plainErrBody).toContain("Type a command first.");
    expect(plainErrBody).not.toContain('data-testid="dock-console-error-open-shell"');
  });
});

describe("DockConsoleSection source & TerminalPanel wiring invariants", () => {
  it("never imports repoStore in DockConsoleSection or TerminalPanel", () => {
    expect(source).not.toContain("repoStore");
    expect(panelSource).not.toContain("repoStore");
  });

  it("refreshes context on repoPath change, visibility change, and run completion, plus debounced git policy preview", () => {
    expect(source).toContain("getConsoleContext(targetPath)");
    expect(source).toContain("refreshContext(currentPath)");
    expect(source).toContain("repoChanged || becameVisible || finishedRun");
    expect(source).toContain("previewConsolePolicy(currentPath, tokenized.argv)");
    expect(source).toContain("250");
  });

  it("supports keyboard autocomplete navigation while preserving ArrowUp/Down history navigation", () => {
    expect(source).toContain("matchConsoleAutocomplete(allSuggestions, history, commandInput, 6)");
    expect(source).toContain('data-testid="dock-console-autocomplete"');
    expect(source).toContain('e.key === "Tab"');
    expect(source).toContain('e.key === "Escape"');
    expect(source).toContain("history[historyIndex]");
  });

  it("wires DockConsoleSection into TerminalPanel with shell, Manvi, CodeView, and snippet split callbacks", () => {
    expect(panelSource).toContain("<DockConsoleSection");
    expect(panelSource).toContain("onOpenInShell={openCommandInShell}");
    expect(panelSource).toContain("onOpenSnippetSplit={openConsoleSnippetSplit}");
    expect(panelSource).toContain("{onOpenInCodeView}");
    expect(panelSource).toContain("onAskMavi={(prompt) => composeMaviThread(prompt)}");
    expect(panelSource).toContain("setTabInitialCommand(tabState, createdId, cleaned)");
    expect(panelSource).toContain("timeoutSecs = 600");
  });
});
