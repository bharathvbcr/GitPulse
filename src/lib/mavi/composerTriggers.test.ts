// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  agentSlashCommands,
  applyTriggerReplacement,
  buildAgentModelOptions,
  createProjectCommandLoader,
  createRepoFileTriggerLoader,
  detectTrigger,
  failedAgentCatalogLaunchers,
  filterAgentModels,
  filterRepoFiles,
  filterSlashCommands,
  formatAgentCatalogError,
  type ProjectCommandState,
  type RepoFileTriggerState,
} from "./composerTriggers";
import type { CatalogState } from "../terminal/agentModelCatalog";
import type { MaviProjectCommand } from "./types";

describe("detectTrigger", () => {
  it("triggers at index 0 for /, @, and &", () => {
    expect(detectTrigger("/", 1)).toEqual({ kind: "/", query: "", start: 0, end: 1 });
    expect(detectTrigger("/rev", 4)).toEqual({ kind: "/", query: "rev", start: 0, end: 4 });
    expect(detectTrigger("@src/main", 9)).toEqual({ kind: "@", query: "src/main", start: 0, end: 9 });
    expect(detectTrigger("&opus", 5)).toEqual({ kind: "&", query: "opus", start: 0, end: 5 });
  });

  it("triggers immediately after spaces, tabs, or newlines", () => {
    expect(detectTrigger("check @foo", 10)).toEqual({ kind: "@", query: "foo", start: 6, end: 10 });
    expect(detectTrigger("line1\n/plan", 11)).toEqual({ kind: "/", query: "plan", start: 6, end: 11 });
    expect(detectTrigger("use\t&agy", 8)).toEqual({ kind: "&", query: "agy", start: 4, end: 8 });
  });

  it("tracks the caret when text follows the active token", () => {
    const text = "inspect @src/lib/mavi/prefs and tests";
    const caret = "inspect @src/lib/mavi/prefs".length;
    expect(detectTrigger(text, caret)).toEqual({
      kind: "@",
      query: "src/lib/mavi/prefs",
      start: 8,
      end: caret,
    });
    expect(detectTrigger(text, caret + 1)).toBeNull();
  });

  it("never triggers mid-word, inside URLs, or inside email addresses", () => {
    expect(detectTrigger("foo/bar", 7)).toBeNull();
    expect(detectTrigger("https://example.com/path", 24)).toBeNull();
    expect(detectTrigger("mail a@b.com", 12)).toBeNull();
    expect(detectTrigger("R&D", 3)).toBeNull();
    expect(detectTrigger("", 0)).toBeNull();
    expect(detectTrigger("/new", 0)).toBeNull();
  });

  it("stops triggering once whitespace follows the token", () => {
    expect(detectTrigger("/new ", 5)).toBeNull();
    expect(detectTrigger("check @src/foo.ts next", 22)).toBeNull();
  });
});

describe("applyTriggerReplacement", () => {
  it("replaces only the active trigger span and preserves surrounding text", () => {
    const text = "please /review before commit";
    const trigger = detectTrigger(text, "please /review".length)!;
    const result = applyTriggerReplacement(
      text,
      trigger,
      "Review the uncommitted changes for bugs, edge cases, and missing tests.",
    );
    expect(result).toEqual({
      text: "please Review the uncommitted changes for bugs, edge cases, and missing tests. before commit",
      caret: 7 + "Review the uncommitted changes for bugs, edge cases, and missing tests.".length,
    });
  });

  it("strips a slash action cleanly when replaced with empty string", () => {
    const text = "/clear";
    const trigger = detectTrigger(text, text.length)!;
    expect(applyTriggerReplacement(text, trigger, "")).toEqual({ text: "", caret: 0 });
  });

  it("inserts a file mention with trailing space", () => {
    const text = "check @pref";
    const trigger = detectTrigger(text, text.length)!;
    expect(applyTriggerReplacement(text, trigger, "@src/lib/mavi/prefs.svelte.ts ")).toEqual({
      text: "check @src/lib/mavi/prefs.svelte.ts ",
      caret: "check @src/lib/mavi/prefs.svelte.ts ".length,
    });
  });
});

describe("agentSlashCommands", () => {
  const project: MaviProjectCommand[] = [
    { name: "deploy", description: "Ship to staging", skill: true },
    { name: "review", description: "The project's own review", skill: false },
  ];

  it("lists what the repository keeps, then what the agent named, each once", () => {
    const items = agentSlashCommands(project, {
      slashCommands: ["deploy", "context", "clear", "review", "ops:rollback", "two words", ""],
      skills: ["deploy", "ops:rollback"],
    });
    expect(items.map((item) => [item.command, item.label, item.description])).toEqual([
      ["/deploy", "Skill", "Ship to staging"],
      ["/review", "Command", "The project's own review"],
      ["/context", "Command", ""],
      ["/ops:rollback", "Skill", ""],
    ]);
    expect(items[0]).toMatchObject({ kind: "agent", insertText: "/deploy " });
    expect(agentSlashCommands([], null)).toEqual([]);
  });

  it("follows Manvi's own commands in the menu, and is found by name or description", () => {
    const agent = agentSlashCommands(project, null);
    const context = { inThread: true, working: false };
    const all = filterSlashCommands("", context, agent);
    expect(all.slice(0, -2)).toEqual(filterSlashCommands("", context));
    expect(all.slice(-2)).toEqual(agent);
    expect(filterSlashCommands("review", context, agent).filter((c) => c.command === "/review").map((c) => c.kind)).toEqual([
      "prompt",
      "agent",
    ]);
    expect(filterSlashCommands("staging", context, agent).map((c) => c.command)).toEqual(["/deploy"]);
  });
});

describe("createProjectCommandLoader", () => {
  const deploy: MaviProjectCommand = { name: "deploy", description: "", skill: true };
  const plan: MaviProjectCommand = { name: "plan-it", description: "", skill: false };

  it("reads when the menu opens, keeps what it has through a failure, and drops it for another repository", async () => {
    const seen: ProjectCommandState[] = [];
    const list = vi.fn<(root: string) => Promise<readonly MaviProjectCommand[]>>();
    const sync = createProjectCommandLoader({ list, describeError: String, onChange: (state) => seen.push(state) });

    expect(sync("/a", false)).toBeNull();
    expect(list).not.toHaveBeenCalled();
    list.mockResolvedValueOnce([deploy]);
    await sync("/a", true);
    expect(seen.at(-1)).toEqual({ commands: [deploy], error: null });
    list.mockRejectedValueOnce("denied");
    await sync("/a", true);
    expect(seen.at(-1)).toEqual({ commands: [deploy], error: "denied" });

    // An answer for the repository just left is not shown for the new one.
    let answer: (found: MaviProjectCommand[]) => void = () => {};
    list.mockReturnValueOnce(new Promise((resolve) => (answer = resolve)));
    const late = sync("/a", true);
    expect(sync("/b", false)).toBeNull();
    answer([plan]);
    await late;
    expect(seen.at(-1)).toEqual({ commands: [], error: null });
    expect(sync(null, true)).toBeNull();
  });
});

describe("filterSlashCommands", () => {
  it("filters thread-only, working-only, and start-page-only commands by context", () => {
    const startPageIds = filterSlashCommands("", { inThread: false, working: false }).map((c) => c.id);
    expect(startPageIds).not.toContain("new");
    expect(startPageIds).not.toContain("changes");
    expect(startPageIds).not.toContain("terminal");
    expect(startPageIds).not.toContain("handoff");
    expect(startPageIds).not.toContain("stop");
    expect(startPageIds).not.toContain("end");
    expect(startPageIds).not.toContain("compact");
    expect(startPageIds).toContain("worktree");
    expect(startPageIds).toContain("customize");
    expect(startPageIds).toContain("clear");
    expect(startPageIds).toContain("attach");
    expect(startPageIds).toContain("explain");
    expect(startPageIds).toContain("diff");
    expect(startPageIds).toContain("fix");
    expect(startPageIds).toContain("refactor");

    const idleThreadIds = filterSlashCommands("", { inThread: true, working: false }).map((c) => c.id);
    expect(idleThreadIds).toContain("attach");
    expect(idleThreadIds).toContain("new");
    expect(idleThreadIds).toContain("changes");
    expect(idleThreadIds).toContain("terminal");
    expect(idleThreadIds).toContain("handoff");
    expect(idleThreadIds).toContain("end");
    expect(idleThreadIds).toContain("compact");
    expect(idleThreadIds).toContain("diff");
    expect(idleThreadIds).toContain("fix");
    expect(idleThreadIds).toContain("refactor");
    expect(idleThreadIds).not.toContain("worktree");
    expect(idleThreadIds).not.toContain("stop");

    const workingThreadIds = filterSlashCommands("", { inThread: true, working: true }).map((c) => c.id);
    expect(workingThreadIds).toContain("stop");
    expect(workingThreadIds).toContain("end");
    expect(workingThreadIds).toContain("compact");
    expect(workingThreadIds).not.toContain("worktree");
  });

  it("provides expected insertText and metadata for prompt and context-scoped commands", () => {
    const startItems = filterSlashCommands("", { inThread: false, working: false });
    const byIdStart = new Map(startItems.map((c) => [c.id, c]));
    expect(byIdStart.get("diff")).toMatchObject({
      command: "/diff",
      kind: "prompt",
      label: "Summarize diff",
      insertText: "Show a concise summary of the current git diff and highlight any risky edits.",
    });
    expect(byIdStart.get("fix")).toMatchObject({
      command: "/fix",
      kind: "prompt",
      label: "Fix issue",
      insertText: "Diagnose the issue, identify the root cause, fix it cleanly, and verify with tests.",
    });
    expect(byIdStart.get("refactor")).toMatchObject({
      command: "/refactor",
      kind: "prompt",
      label: "Refactor target",
      insertText:
        "Refactor the target code for clarity and maintainability without changing behavior, then verify tests pass.",
    });
    expect(byIdStart.get("worktree")).toMatchObject({
      command: "/worktree",
      kind: "action",
      label: "Toggle worktree",
      requiresStartPage: true,
    });
    expect(byIdStart.get("attach")).toMatchObject({
      id: "attach",
      command: "/attach",
      kind: "action",
      label: "Attach files",
      description: "Pick files or images to attach to this message",
    });

    const threadItems = filterSlashCommands("", { inThread: true, working: false });
    const byIdThread = new Map(threadItems.map((c) => [c.id, c]));
    expect(byIdThread.get("compact")).toMatchObject({
      command: "/compact",
      kind: "prompt",
      label: "Compact summary",
      requiresThread: true,
      insertText: "Summarize our progress so far, key decisions made, and what remains.",
    });
    expect(byIdThread.get("end")).toMatchObject({
      command: "/end",
      kind: "action",
      label: "End session",
      requiresThread: true,
    });
  });

  it("matches query case-insensitively across command, label, and description", () => {
    const byCmd = filterSlashCommands("HAND", { inThread: true, working: false });
    expect(byCmd.map((c) => c.id)).toEqual(["handoff"]);

    const ranked = filterSlashCommands("han", { inThread: true, working: false });
    expect(ranked[0]?.id).toBe("handoff");

    const byDesc = filterSlashCommands("worktree", { inThread: true, working: false });
    expect(byDesc.map((c) => c.id)).toEqual(["terminal"]);

    const byPrompt = filterSlashCommands("TEST", { inThread: false, working: false });
    expect(byPrompt.map((c) => c.id)).toContain("tests");
  });

  it("returns empty for non-matching queries like a double slash", () => {
    expect(filterSlashCommands("/", { inThread: true, working: true })).toEqual([]);
  });
});

describe("filterRepoFiles", () => {
  const files = [
    "README.md",
    "docs/mavi/guide.md",
    "src/lib/components/mavi/MaviComposer.svelte",
    "src/lib/components/mavi/MaviView.svelte",
    "src/lib/mavi/prefs.svelte.ts",
    "src/lib/mavi/scrollPin.ts",
    "src/lib/mavi/composerTriggers.ts",
    "src/app.css",
  ];

  it("prioritizes touched files when query is empty and respects limit", () => {
    const result = filterRepoFiles(files, "", ["src/lib/mavi/scrollPin.ts", "src/app.css"], 4);
    expect(result).toEqual([
      "src/lib/mavi/scrollPin.ts",
      "src/app.css",
      "README.md",
      "docs/mavi/guide.md",
    ]);
  });

  it("prioritizes priorityPaths, then filename prefix/substring, then path matches", () => {
    const result = filterRepoFiles(files, "mavi", ["src/lib/mavi/prefs.svelte.ts"]);
    expect(result[0]).toBe("src/lib/mavi/prefs.svelte.ts");
    // Filename prefix matches ("MaviComposer.svelte", "MaviView.svelte") rank before path-only matches
    expect(result.slice(1, 3)).toEqual([
      "src/lib/components/mavi/MaviView.svelte",
      "src/lib/components/mavi/MaviComposer.svelte",
    ]);
  });

  it("defaults limit to 12 and handles limit <= 0", () => {
    const many = Array.from({ length: 30 }, (_, i) => `src/file-${i}.ts`);
    expect(filterRepoFiles(many, "")).toHaveLength(12);
    expect(filterRepoFiles(many, "", undefined, 0)).toEqual([]);
  });
});

describe("buildAgentModelOptions & filterAgentModels", () => {
  it("builds default entries for both agents, deduplicates Claude aliases, and appends Antigravity models", () => {
    const options = buildAgentModelOptions({
      claude: [
        { id: "opus", label: "Claude Opus" },
        { id: "claude-sonnet-4-5", label: "Sonnet 4.5" },
      ],
      agy: [
        { id: "gemini-2.5-pro", label: "Gemini 2.5 Pro" },
        { id: "gemini-2.5-pro", label: "Duplicate" },
        { id: "claude-sonnet-4-thinking", label: null },
      ],
    });

    const defaults = options.filter((o) => o.isAgentDefault);
    expect(defaults.map((d) => ({ agent: d.agent, label: d.label, model: d.model }))).toEqual([
      { agent: "claude", label: "Claude Code", model: null },
      { agent: "agy", label: "Antigravity", model: null },
    ]);

    const claudeIds = options.filter((o) => o.agent === "claude" && !o.isAgentDefault).map((o) => o.model);
    expect(claudeIds).toEqual(["fable", "opus", "sonnet", "haiku", "claude-sonnet-4-5"]);
    expect(options.find((o) => o.id === "claude:opus")?.label).toBe("Claude Opus");

    const agyModels = options.filter((o) => o.agent === "agy" && !o.isAgentDefault);
    expect(agyModels.map((o) => o.model)).toEqual(["gemini-2.5-pro", "claude-sonnet-4-thinking"]);
    expect(agyModels[1]?.label).toBe("claude-sonnet-4-thinking");
  });

  it("still provides Claude fallback aliases and Antigravity default when catalogs are empty", () => {
    const options = buildAgentModelOptions({});
    expect(options.some((o) => o.agent === "agy" && o.isAgentDefault)).toBe(true);
    expect(options.filter((o) => o.agent === "claude" && !o.isAgentDefault).map((o) => o.model)).toEqual([
      "fable",
      "opus",
      "sonnet",
      "haiku",
    ]);
  });

  it("filters across agent, agentLabel, model, label, and detail with default limit 14", () => {
    const options = buildAgentModelOptions({
      agy: Array.from({ length: 16 }, (_, i) => ({ id: `agy-model-${i}`, label: `Model ${i}` })),
    });

    expect(filterAgentModels(options, "")).toHaveLength(14);
    expect(filterAgentModels(options, "antigravity").every((o) => o.agent === "agy")).toBe(true);
    expect(filterAgentModels(options, "opus").map((o) => o.id)).toEqual(["claude:opus"]);
    expect(filterAgentModels(options, "agy-model-12").map((o) => o.model)).toEqual(["agy-model-12"]);
  });
});

describe("formatAgentCatalogError & failedAgentCatalogLaunchers", () => {
  const readyState: CatalogState = {
    status: "ready",
    catalog: {
      launcher: "claude",
      models: [{ id: "opus", label: "Opus", source: "cli" }],
      listing: "known",
      command: null,
      fetched_at: 1,
      cached: false,
      skipped: 0,
      truncated: false,
      error: null,
    },
  };
  const loadingState: CatalogState = { status: "loading", previous: null };

  it("returns null and empty launchers when no catalog failed", () => {
    expect(formatAgentCatalogError({})).toBeNull();
    expect(formatAgentCatalogError({ claude: readyState, agy: loadingState })).toBeNull();
    expect(failedAgentCatalogLaunchers({ claude: readyState, agy: loadingState })).toEqual([]);
  });

  it("formats single-launcher catalog failures with the launcher label", () => {
    const claudeFailed: CatalogState = { status: "failed", message: "Claude CLI not found.", previous: null };
    const agyFailed: CatalogState = { status: "failed", message: "Antigravity timed out.", previous: null };

    expect(formatAgentCatalogError({ claude: claudeFailed, agy: readyState })).toBe(
      "Claude Code: Claude CLI not found.",
    );
    expect(failedAgentCatalogLaunchers({ claude: claudeFailed, agy: readyState })).toEqual(["claude"]);

    expect(formatAgentCatalogError({ claude: readyState, agy: agyFailed })).toBe(
      "Antigravity: Antigravity timed out.",
    );
    expect(failedAgentCatalogLaunchers({ claude: readyState, agy: agyFailed })).toEqual(["agy"]);
  });

  it("combines dual-launcher failures and deduplicates identical messages", () => {
    const claudeFailed: CatalogState = { status: "failed", message: "CLI missing", previous: null };
    const agyFailed: CatalogState = { status: "failed", message: "Network offline", previous: null };
    expect(formatAgentCatalogError({ claude: claudeFailed, agy: agyFailed })).toBe(
      "Claude Code: CLI missing · Antigravity: Network offline",
    );
    expect(failedAgentCatalogLaunchers({ claude: claudeFailed, agy: agyFailed })).toEqual(["claude", "agy"]);

    const sameAgy: CatalogState = { status: "failed", message: "CLI missing", previous: null };
    expect(formatAgentCatalogError({ claude: claudeFailed, agy: sameAgy })).toBe(
      "Claude Code & Antigravity: CLI missing",
    );
  });

  it("falls back to generic copy when a failed state carries a blank message", () => {
    const blankFailed: CatalogState = { status: "failed", message: "   ", previous: null };
    expect(formatAgentCatalogError({ agy: blankFailed })).toBe("Antigravity: Couldn't load models.");
  });
});

describe("createRepoFileTriggerLoader", () => {
  function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<T>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    return { promise, resolve, reject };
  }

  it("surfaces listRepoFiles failures, avoids automatic retry loops, and retries with force: true", async () => {
    const states: RepoFileTriggerState[] = [];
    const list = vi
      .fn<(repoPath: string, options?: { force?: boolean }) => Promise<readonly string[]>>()
      .mockRejectedValueOnce(new Error("permission denied"))
      .mockResolvedValueOnce(["src/main.ts", "README.md"]);

    const loader = createRepoFileTriggerLoader({
      list,
      peek: () => null,
      describeError: (err) => `files: ${(err as Error).message}`,
      onChange: (next) => states.push(next),
    });

    await loader.ensure("/repo/a");
    expect(list).toHaveBeenCalledTimes(1);
    expect(list).toHaveBeenLastCalledWith("/repo/a", undefined);
    expect(loader.getState()).toEqual({
      files: [],
      loading: false,
      error: "files: permission denied",
    });

    // Subsequent reactive ensure() for the same failed repo must not spin in a retry loop.
    expect(loader.ensure("/repo/a")).toBeNull();
    expect(list).toHaveBeenCalledTimes(1);

    // Explicit retry forces a fresh listing and clears the error on success.
    await loader.retry("/repo/a");
    expect(list).toHaveBeenCalledTimes(2);
    expect(list).toHaveBeenLastCalledWith("/repo/a", { force: true });
    expect(loader.getState()).toEqual({
      files: ["src/main.ts", "README.md"],
      loading: false,
      error: null,
    });
  });

  it("preserves previously cached files when a forced refresh fails", async () => {
    const list = vi
      .fn<(repoPath: string, options?: { force?: boolean }) => Promise<readonly string[]>>()
      .mockRejectedValueOnce(new Error("disk busy"));

    const loader = createRepoFileTriggerLoader({
      list,
      peek: (path) => (path === "/repo/a" ? ["cached.ts"] : null),
      describeError: (err) => (err as Error).message,
      onChange: () => {},
    });

    loader.syncRepo("/repo/a");
    expect(loader.getState().files).toEqual(["cached.ts"]);

    await loader.retry("/repo/a");
    expect(loader.getState()).toEqual({
      files: ["cached.ts"],
      loading: false,
      error: "disk busy",
    });
  });

  it("ignores stale listing resolutions and rejections after switching repositories", async () => {
    const reqA = deferred<readonly string[]>();
    const reqB = deferred<readonly string[]>();
    const list = vi.fn((repoPath: string) => (repoPath === "/repo/a" ? reqA.promise : reqB.promise));

    const loader = createRepoFileTriggerLoader({
      list,
      peek: () => null,
      describeError: (err) => String(err),
      onChange: () => {},
    });

    const pA = loader.ensure("/repo/a");
    expect(loader.getState().loading).toBe(true);

    // Switch to /repo/b before /repo/a settles.
    const pB = loader.ensure("/repo/b");
    reqB.resolve(["b.ts"]);
    await pB;
    expect(loader.getState()).toEqual({
      files: ["b.ts"],
      loading: false,
      error: null,
    });

    // Stale rejection or resolution from /repo/a must be ignored.
    reqA.reject(new Error("stale failure"));
    await pA;
    expect(loader.getState()).toEqual({
      files: ["b.ts"],
      loading: false,
      error: null,
    });
  });

  it("clears previous failure latch when switching back to a repository after changing repos", async () => {
    const list = vi
      .fn<(repoPath: string, options?: { force?: boolean }) => Promise<readonly string[]>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce(["a.ts"]);

    const loader = createRepoFileTriggerLoader({
      list,
      peek: () => null,
      describeError: (err) => (err as Error).message,
      onChange: () => {},
    });

    await loader.ensure("/repo/a");
    expect(loader.getState().error).toBe("offline");

    loader.syncRepo("/repo/b");
    expect(loader.getState()).toEqual({ files: [], loading: false, error: null });

    await loader.ensure("/repo/a");
    expect(list).toHaveBeenCalledTimes(2);
    expect(loader.getState()).toEqual({ files: ["a.ts"], loading: false, error: null });
  });
});

describe("skill discovery origins, /mcp action, and menu grouping", () => {
  it("exposes /mcp only inside a thread", () => {
    const inThread = filterSlashCommands("mcp", { inThread: true, working: false });
    expect(inThread.map((c) => c.id)).toEqual(["mcp"]);
    expect(inThread[0]?.kind).toBe("action");
    expect(filterSlashCommands("mcp", { inThread: true, working: false, claude: false })).toEqual([]);
    const onStartPage = filterSlashCommands("mcp", { inThread: false, working: false });
    expect(onStartPage.map((c) => c.id)).not.toContain("mcp");
  });

  it("merges disk sources, runtime skills, terminal slash commands, and plugin provenance with deterministic grouping", async () => {
    const { agentSlashCommands, orderSlashCommandsForMenu, slashCommandGroupOf } = await import("./composerTriggers");
    const items = agentSlashCommands(
      [
        { name: "deploy", description: "Deploy app", skill: false, source: "repo" },
        { name: "audit", description: "Security audit", skill: true, source: "user" },
      ],
      {
        slashCommands: ["deploy", "status", "doctor", "acme:lint"],
        terminalSlashCommands: ["doctor"],
        skills: ["audit", "playwright:browse"],
        plugins: [{ name: "playwright", source: null, version: null }],
      },
    );

    const byCmd = new Map(items.map((item) => [item.command, item]));
    expect(byCmd.get("/deploy")).toMatchObject({ origin: "repo", skill: false });
    expect(byCmd.get("/audit")).toMatchObject({ origin: "user", skill: true });
    expect(byCmd.get("/playwright:browse")).toMatchObject({ origin: "plugin", skill: true });
    // Bound to a terminal, which Mavi's agent does not have.
    expect(byCmd.has("/doctor")).toBe(false);
    // No plugin of that name was listed.
    expect(byCmd.get("/acme:lint")).toMatchObject({ origin: "runtime" });
    expect(byCmd.get("/status")).toMatchObject({ origin: "runtime", skill: false });

    const ordered = orderSlashCommandsForMenu([
      ...filterSlashCommands("", { inThread: true, working: false }, items),
    ]);
    const groups = ordered.map((item) => slashCommandGroupOf(item));
    const firstCommands = groups.indexOf("commands");
    const firstSkills = groups.indexOf("skills");
    expect(groups[0]).toBe("actions");
    expect(firstCommands).toBeGreaterThan(0);
    expect(firstSkills).toBeGreaterThan(firstCommands);
  });
});
