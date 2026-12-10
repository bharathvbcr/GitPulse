import { beforeEach, describe, expect, it } from "vitest";
import type { CollisionRisk } from "../insights/types";
import type { ConsoleContext } from "./consoleContext";
import {
  MAX_PINNED_COMMANDS,
  buildConsoleSuggestions,
  filterConsoleSuggestions,
  isShellSyntaxError,
  loadPinnedCommands,
  matchConsoleAutocomplete,
  togglePinnedCommand,
} from "./consoleSuggestions";
import { tokenizeCommand } from "./tokenize";

function makeContext(overrides: Partial<ConsoleContext> = {}): ConsoleContext {
  return {
    repo_path: "/Users/dev/app",
    stacks: ["node"],
    package_manager: "bun",
    git: {
      ok: true,
      branch: "main",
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
      ...overrides.git,
    },
    code_map: {
      available: true,
      ready: true,
      fresh: true,
      ...overrides.code_map,
    },
    scripts: overrides.scripts ?? [
      {
        command: "bun run check",
        label: "Typecheck",
        source: "package.json",
        kind: "verify",
        long_running: false,
      },
      {
        command: "bun run build",
        label: "Build",
        source: "package.json",
        kind: "build",
        long_running: false,
      },
      {
        command: "bun run dev",
        label: "Dev server",
        source: "package.json",
        kind: "dev",
        long_running: true,
      },
    ],
    ...(overrides.repo_path ? { repo_path: overrides.repo_path } : {}),
    ...(overrides.stacks ? { stacks: overrides.stacks } : {}),
    ...(overrides.package_manager !== undefined
      ? { package_manager: overrides.package_manager }
      : {}),
  };
}

function makeCollision(overrides: Partial<CollisionRisk> = {}): CollisionRisk {
  return {
    ok: true,
    error: "",
    overlapping_files: 0,
    worktrees_involved: 0,
    scanned_worktrees: 2,
    unscanned_worktrees: 0,
    failed_worktrees: 0,
    truncated: false,
    items: [],
    shared_worktree_files: 0,
    shared_worktrees: [],
    sessions_ok: true,
    sessions_error: "",
    ...overrides,
  };
}

describe("buildConsoleSuggestions", () => {
  it("prioritizes conflicts (100) including operation-specific rebase commands", () => {
    const context = makeContext({
      git: {
        ok: true,
        branch: null,
        detached: true,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicted: 2,
        ahead: null,
        behind: null,
        stash_count: 0,
        operation: "rebase",
        worktree_count: 1,
        dirty_worktrees: 1,
      },
    });

    const suggestions = buildConsoleSuggestions({ context });
    const top = suggestions.filter((s) => s.priority === 100);
    expect(top.every((s) => s.tone === "danger" && s.recommended)).toBe(true);
    expect(top.map((s) => s.command)).toEqual(
      expect.arrayContaining([
        "git diff --name-only --diff-filter=U",
        "git status --short",
        "git rebase --continue",
        "git rebase --abort",
      ]),
    );
    expect(top.find((s) => s.command === "git rebase --continue")?.mutates).toBe(true);
  });

  it("raises collision suggestions at priority 92", () => {
    const suggestions = buildConsoleSuggestions({
      context: makeContext(),
      collision: makeCollision({ overlapping_files: 2 }),
    });

    const warnItems = suggestions.filter((s) => s.priority === 92);
    expect(warnItems.every((s) => s.tone === "warn" && s.recommended)).toBe(true);
    expect(warnItems.map((s) => s.command)).toEqual([
      "git status --short",
      "git worktree list",
      "git diff --stat",
    ]);
  });

  it("promotes diagnostic follow-ups at priority 85 when lastExecution failed", () => {
    const suggestions = buildConsoleSuggestions({
      context: makeContext(),
      lastExecution: {
        command: "bun run test",
        result: {
          command: "bun run test",
          gated: false,
          policy: null,
          timed_out: false,
          exit_code: 1,
          stdout_tail: "",
          stderr_tail: "Cannot find module 'vitest'",
          truncated: false,
          truncation_reason: null,
          duration_ms: 50,
        },
      },
    });

    const diag = suggestions.find((s) => s.command === "bun install");
    expect(diag).toBeDefined();
    expect(diag?.priority).toBe(85);
    expect(diag?.recommended).toBe(true);
    expect(diag?.mutates).toBe(true);
  });

  it("includes dirty tree diffs and verify/test/lint scripts at 78, divergence at 72, stash at 65, stale code map at 62", () => {
    const context = makeContext({
      git: {
        ok: true,
        branch: "feat/x",
        detached: false,
        staged: 1,
        unstaged: 2,
        untracked: 3,
        conflicted: 0,
        ahead: 2,
        behind: 1,
        stash_count: 1,
        operation: null,
        worktree_count: 3,
        dirty_worktrees: 1,
      },
      code_map: {
        available: true,
        ready: true,
        fresh: false,
      },
    });

    const suggestions = buildConsoleSuggestions({ context });
    const byCmd = new Map(suggestions.map((s) => [s.command, s]));

    expect(byCmd.get("git diff --cached --stat")?.priority).toBe(78);
    expect(byCmd.get("git diff --stat")?.priority).toBe(78);
    expect(byCmd.get("git status --short --untracked-files=all")?.priority).toBe(78);
    expect(byCmd.get("bun run check")?.priority).toBe(78);
    expect(byCmd.get("git log --oneline HEAD..@{u}")?.priority).toBe(72);
    expect(byCmd.get("git log --oneline @{u}..HEAD")?.priority).toBe(72);
    expect(byCmd.get("git stash list")?.priority).toBe(65);
    expect(byCmd.get("devmap build --manifest")).toMatchObject({
      label: "Rebuild code map",
      priority: 62,
      tone: "warn",
      recommended: true,
    });
    expect(byCmd.get("git worktree list")?.priority).toBe(55);
    expect(byCmd.get("bun run dev")).toMatchObject({
      priority: 50,
      preferShell: true,
      recommended: false,
    });
  });

  it("deduplicates by normalized command and keeps highest priority", () => {
    const context = makeContext({
      git: {
        ok: true,
        branch: "main",
        detached: false,
        staged: 0,
        unstaged: 1,
        untracked: 0,
        conflicted: 0,
        ahead: 0,
        behind: 0,
        stash_count: 0,
        operation: null,
        worktree_count: 1,
        dirty_worktrees: 0,
      },
    });

    const suggestions = buildConsoleSuggestions({
      context,
      pinned: ["  git   diff   --stat "],
      history: ["git diff --stat"],
    });

    const matches = suggestions.filter((s) => s.command.replace(/\s+/g, " ") === "git diff --stat");
    expect(matches).toHaveLength(1);
    expect(matches[0]?.priority).toBe(78);
  });

  it("falls back to safe baseline commands without unverified npm/cargo commands when context is null", () => {
    const suggestions = buildConsoleSuggestions({ context: null });
    const cmds = suggestions.map((s) => s.command);

    expect(cmds).toEqual([
      "git status --short",
      "git diff --stat",
      "git log -n 8 --oneline",
      "git branch -vv",
      "git worktree list",
    ]);
    expect(cmds).not.toContain("npm test");
    expect(cmds).not.toContain("cargo check");
    expect(suggestions.filter((s) => s.recommended).length).toBeGreaterThan(0);
  });
});

describe("filterConsoleSuggestions & matchConsoleAutocomplete", () => {
  const suggestions = buildConsoleSuggestions({
    context: makeContext({
      git: {
        ok: true,
        branch: "main",
        detached: false,
        staged: 1,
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
    }),
    pinned: ["git log -n 10 --oneline"],
    history: ["git show HEAD"],
  });

  it("filters by category and multi-term query", () => {
    expect(
      filterConsoleSuggestions(suggestions, { category: "recommended" }).every(
        (s) => s.recommended,
      ),
    ).toBe(true);
    expect(
      filterConsoleSuggestions(suggestions, { category: "verify" }).map((s) => s.command),
    ).toContain("bun run check");
    expect(
      filterConsoleSuggestions(suggestions, { category: "pinned" }).map((s) => s.command),
    ).toEqual(["git log -n 10 --oneline"]);
    expect(
      filterConsoleSuggestions(suggestions, { query: "staged diff" }).map((s) => s.command),
    ).toEqual(["git diff --cached --stat"]);
  });

  it("returns empty autocomplete for blank input and ranks prefix matches first", () => {
    expect(matchConsoleAutocomplete(suggestions, ["git status"], "   ")).toEqual([]);
    const matches = matchConsoleAutocomplete(suggestions, ["git status --branch"], "git st", 3);
    expect(matches.length).toBeLessThanOrEqual(3);
    expect(matches[0]?.command.startsWith("git st")).toBe(true);
  });
});

describe("isShellSyntaxError", () => {
  it("detects tokenizeCommand shell syntax refusals and ignores non-shell errors", () => {
    const pipeErr = tokenizeCommand("git status | head -n 5");
    expect(pipeErr.ok).toBe(false);
    if (!pipeErr.ok) expect(isShellSyntaxError(pipeErr.error)).toBe(true);

    const quoteErr = tokenizeCommand('git commit -m "unterminated');
    expect(quoteErr.ok).toBe(false);
    if (!quoteErr.ok) expect(isShellSyntaxError(quoteErr.error)).toBe(false);

    expect(isShellSyntaxError(null)).toBe(false);
    expect(isShellSyntaxError("No repository open.")).toBe(false);
  });
});

describe("pinned command persistence", () => {
  const storage = new Map<string, string>();
  const mockLocalStorage = {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => {
      storage.set(key, value);
    },
    removeItem: (key: string) => {
      storage.delete(key);
    },
    clear: () => {
      storage.clear();
    },
    key: (index: number) => Array.from(storage.keys())[index] ?? null,
    get length() {
      return storage.size;
    },
  };

  beforeEach(() => {
    storage.clear();
    Object.defineProperty(globalThis, "localStorage", {
      value: mockLocalStorage,
      configurable: true,
      writable: true,
    });
  });

  it("pins, unpins, isolates per repository, and caps at 24 entries", () => {
    const repoA = "/Users/dev/repo-a";
    const repoB = "/Users/dev/repo-b";

    expect(loadPinnedCommands(repoA)).toEqual([]);
    expect(togglePinnedCommand(repoA, "git status --short")).toEqual(["git status --short"]);
    expect(loadPinnedCommands(repoB)).toEqual([]);

    // Toggling the same command (even with extra whitespace) removes it.
    expect(togglePinnedCommand(repoA, "  git   status  --short ")).toEqual([]);

    for (let i = 1; i <= 30; i++) {
      togglePinnedCommand(repoA, `cmd-${i}`);
    }
    const capped = loadPinnedCommands(repoA);
    expect(capped).toHaveLength(MAX_PINNED_COMMANDS);
    expect(capped[0]).toBe("cmd-30");
  });

  it("handles missing or throwing localStorage safely", () => {
    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem() {
          throw new Error("denied");
        },
        setItem() {
          throw new Error("quota");
        },
      },
      configurable: true,
      writable: true,
    });

    expect(loadPinnedCommands("/Users/dev/repo-a")).toEqual([]);
    expect(togglePinnedCommand("/Users/dev/repo-a", "git status")).toEqual(["git status"]);
  });
});
