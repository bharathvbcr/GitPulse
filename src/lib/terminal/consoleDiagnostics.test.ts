// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  analyzeConsoleExecution,
  buildMaviDiagnosticPrompt,
  extractFileReferences,
  type ConsoleExecutionLike,
} from "./consoleDiagnostics";
import type { ConsoleContext } from "./consoleContext";
import type { PolicyVerdict } from "../stores/harnessStore";
import type { TerminalRunResult } from "./runResult";

function makeResult(overrides: Partial<TerminalRunResult> = {}): TerminalRunResult {
  return {
    command: "npm test",
    gated: false,
    policy: null,
    timed_out: false,
    cancelled: false,
    exit_code: 0,
    stdout_tail: "",
    stderr_tail: "",
    truncated: false,
    truncation_reason: null,
    duration_ms: 120,
    ...overrides,
  };
}

function makePolicy(overrides: Partial<PolicyVerdict> = {}): PolicyVerdict {
  return {
    status: "allowed",
    checked: true,
    target: "git",
    rule: "",
    severity: "",
    reason: "",
    demoted: "",
    grant_id: "",
    granted_by: "",
    widened: "",
    degraded: [],
    task_id: "",
    detail: "",
    detail_code: "",
    ...overrides,
  };
}

function makeContext(overrides: Partial<ConsoleContext> = {}): ConsoleContext {
  return {
    repo_path: "/Users/dev/app",
    stacks: ["node", "rust"],
    package_manager: "bun",
    git: {
      ok: true,
      branch: "feat/console",
      detached: false,
      staged: 0,
      unstaged: 0,
      untracked: 0,
      conflicted: 0,
      ahead: 0,
      behind: 0,
      stash_count: 0,
      operation: null,
      worktree_count: 1,
      dirty_worktrees: 0,
    },
    code_map: {
      available: true,
      ready: true,
      fresh: true,
    },
    scripts: [
      { command: "bun run check", label: "Typecheck", source: "package.json", kind: "verify", long_running: false },
      { command: "bun run test", label: "Test", source: "package.json", kind: "test", long_running: false },
    ],
    ...overrides,
  };
}

describe("extractFileReferences", () => {
  it("strips ANSI escapes and parses path:line, Rust arrows, TypeScript parens, and Python tracebacks", () => {
    const output = [
      "\u001b[31merror[E0308]\u001b[0m: mismatched types",
      "  --> src-tauri/src/terminal/console_context.rs:42:13",
      "src/lib/terminal/consoleSuggestions.ts(105,12): error TS2345: Argument of type",
      '  File "bench/stress_test.py", line 944, in main',
      " ❯ ./src/lib/terminal/consoleDiagnostics.test.ts:18:5",
    ].join("\n");

    expect(extractFileReferences(output)).toEqual([
      {
        path: "src-tauri/src/terminal/console_context.rs",
        line: 42,
        display: "src-tauri/src/terminal/console_context.rs:42",
      },
      {
        path: "src/lib/terminal/consoleSuggestions.ts",
        line: 105,
        display: "src/lib/terminal/consoleSuggestions.ts:105",
      },
      {
        path: "bench/stress_test.py",
        line: 944,
        display: "bench/stress_test.py:944",
      },
      {
        path: "src/lib/terminal/consoleDiagnostics.test.ts",
        line: 18,
        display: "src/lib/terminal/consoleDiagnostics.test.ts:18",
      },
    ]);
  });

  it("ignores URLs, node internals, and absolute system paths", () => {
    const output = [
      "See https://example.com/docs/src/app.ts:42 for details",
      "Listening on http://localhost:5173/src/main.ts:10",
      "    at node:internal/process/task_queues:95:5",
      "/usr/local/lib/node_modules/vitest/index.js:12:3",
      "/System/Library/Frameworks/CoreFoundation.framework/Headers/CFBase.h:88:1",
      "/etc/hosts:1",
      "C:\\Windows\\System32\\kernel32.dll:1",
      "src/lib/real.ts:27:4",
    ].join("\n");

    expect(extractFileReferences(output)).toEqual([
      { path: "src/lib/real.ts", line: 27, display: "src/lib/real.ts:27" },
    ]);
  });

  it("deduplicates repeated references and respects limit", () => {
    const output = [
      "src/a.ts:10:1",
      "./src/a.ts:10:5",
      "src/b.ts:20",
      "src/c.ts:30",
      "src/d.ts:40",
    ].join("\n");

    expect(extractFileReferences(output, 2)).toEqual([
      { path: "src/a.ts", line: 10, display: "src/a.ts:10" },
      { path: "src/b.ts", line: 20, display: "src/b.ts:20" },
    ]);
  });
});

describe("analyzeConsoleExecution", () => {
  it("detects Manvi policy blocks and suggests safe inspection commands", () => {
    const entry: ConsoleExecutionLike = {
      command: "git push --force",
      result: makeResult({
        command: "git push --force",
        gated: true,
        exit_code: 1,
        policy: makePolicy({
          status: "blocked",
          reason: "Force push is blocked by Manvi policy.",
        }),
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext());
    expect(analysis.kind).toBe("blocked");
    expect(analysis.summary).toContain("Force push is blocked");
    expect(analysis.canAskMavi).toBe(true);
    expect(analysis.canRetryLonger).toBe(false);
    expect(analysis.followUps.some((f) => f.command === "git status --short")).toBe(true);
  });

  it("detects timeouts and enables a 15m retry plus shell fallback", () => {
    const entry: ConsoleExecutionLike = {
      command: "cargo test",
      result: makeResult({
        command: "cargo test",
        timed_out: true,
        cancelled: false,
        exit_code: null,
        duration_ms: 600_000,
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext());
    expect(analysis.kind).toBe("timed_out");
    expect(analysis.canRetryLonger).toBe(true);
    expect(analysis.retryTimeoutSecs).toBe(900);
    expect(analysis.canAskMavi).toBe(true);
    expect(analysis.followUps.some((f) => f.preferShell)).toBe(true);
  });

  it("detects missing JS dependencies using context package manager", () => {
    const entry: ConsoleExecutionLike = {
      command: "bun run test",
      result: makeResult({
        command: "bun run test",
        exit_code: 1,
        stderr_tail: "error: Cannot find module 'vitest' from 'src/foo.test.ts'",
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext({ package_manager: "pnpm" }));
    expect(analysis.kind).toBe("failed");
    expect(analysis.followUps).toContainEqual(
      expect.objectContaining({
        command: "pnpm install",
        mutates: true,
      }),
    );
  });

  it("detects uncommitted changes blocking git operations", () => {
    const entry: ConsoleExecutionLike = {
      command: "git rebase main",
      result: makeResult({
        command: "git rebase main",
        exit_code: 1,
        stderr_tail: "error: cannot rebase: You have unstaged changes.\nPlease commit your changes or stash them before you rebase.",
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext());
    const cmds = analysis.followUps.map((f) => f.command);
    expect(cmds).toContain("git status --short");
    expect(cmds).toContain("git diff --stat");
    expect(cmds).toContain("git stash push -u");
  });

  it("detects missing upstream branch and offers tracking + push", () => {
    const entry: ConsoleExecutionLike = {
      command: "git pull",
      result: makeResult({
        command: "git pull",
        exit_code: 1,
        stderr_tail: "There is no tracking information for the current branch.",
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext());
    const cmds = analysis.followUps.map((f) => f.command);
    expect(cmds).toContain("git branch -vv");
    expect(cmds).toContain("git push -u origin feat/console");
  });

  it("detects merge conflicts and offers conflict inspection & abort", () => {
    const entry: ConsoleExecutionLike = {
      command: "git merge main",
      result: makeResult({
        command: "git merge main",
        exit_code: 1,
        stdout_tail: "CONFLICT (content): Merge conflict in src/App.svelte\nAutomatic merge failed; fix conflicts and then commit the result.",
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext());
    const cmds = analysis.followUps.map((f) => f.command);
    expect(cmds).toContain("git diff --name-only --diff-filter=U");
    expect(cmds).toContain("git status --short");
    expect(cmds).toContain("git merge --abort");
  });

  it("detects command not found and suggests opening in Shell", () => {
    const entry: ConsoleExecutionLike = {
      command: "custom-tool --check",
      result: makeResult({
        command: "custom-tool --check",
        exit_code: 127,
        stderr_tail: "zsh:1: custom-tool: command not found",
      }),
    };

    const analysis = analyzeConsoleExecution(entry, makeContext());
    expect(analysis.followUps).toContainEqual(
      expect.objectContaining({
        command: "custom-tool --check",
        preferShell: true,
      }),
    );
  });

  it("proposes post-success next steps for git status and git diff", () => {
    const statusAnalysis = analyzeConsoleExecution(
      {
        command: "git status",
        result: makeResult({
          command: "git status",
          stdout_tail: " M src/lib/terminal/consoleContext.ts",
        }),
      },
      makeContext(),
    );
    expect(statusAnalysis.kind).toBe("ok");
    expect(statusAnalysis.canAskMavi).toBe(false);
    expect(statusAnalysis.followUps.some((f) => f.command === "git diff --stat")).toBe(true);

    const diffAnalysis = analyzeConsoleExecution(
      {
        command: "git diff --stat",
        result: makeResult({
          command: "git diff --stat",
          stdout_tail: " src/App.svelte | 4 ++--",
        }),
      },
      makeContext(),
    );
    expect(diffAnalysis.kind).toBe("ok");
    expect(diffAnalysis.followUps.some((f) => f.command === "bun run check")).toBe(true);
  });
});

describe("buildMaviDiagnosticPrompt", () => {
  it("stays under 4000 characters even with huge command output", () => {
    const huge = "error line\n".repeat(1000);
    const entry: ConsoleExecutionLike = {
      command: "bun run test",
      result: makeResult({
        command: "bun run test",
        exit_code: 1,
        stderr_tail: huge,
        stdout_tail: huge,
      }),
    };
    const analysis = analyzeConsoleExecution(entry, makeContext());
    const prompt = buildMaviDiagnosticPrompt(entry, analysis);

    expect(prompt.length).toBeLessThan(4000);
    expect(prompt).toContain("Command: bun run test");
    expect(prompt).toContain("Outcome: failed");
  });
});
