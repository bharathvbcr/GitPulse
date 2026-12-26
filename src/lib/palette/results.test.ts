// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import Search from "@lucide/svelte/icons/search";
import { clearPin } from "../files/pinRequests";
import { revealRequest } from "../files/revealRequests";
import { repoStore } from "../stores/repoStore";
import type { PaletteItem, Ranking } from "./model";
import { branchItems, composeMixed, composeStart, fileItems, filesFromHistory, looksLikePath, looksLikeSymbol, MIXED_LIMITS, openFile, parseFileTarget, textItems, type MixedSources } from "./results";
import { MAX_SUGGESTIONS, suggestedCommands, suggestionRows } from "./suggest";

const row = (id: string, extra: Partial<PaletteItem> = {}): PaletteItem => ({ id, label: id, category: "Test", icon: Search, action: () => {}, ...extra });
const ranking = (count: number, best: number, prefix: string): Ranking<PaletteItem> => ({ corrected: null, rows: Array.from({ length: count }, (_, i) => ({ item: row(`${prefix}${i}`), score: best - i })) });
const none = ranking(0, 0, "");
const sources = (extra: Partial<MixedSources>): MixedSources => ({ text: "x", commands: none, files: { items: [], total: 0, best: -1 }, branches: none, commits: none, symbols: [], matches: [], more: () => {}, ...extra });
const groups = (items: PaletteItem[]) => [...new Set(items.map(({ group }) => group))];

beforeEach(() => { vi.restoreAllMocks(); clearPin(); });

describe("a place in a file", () => {
  it.each([
    ["model.ts:42", "model.ts", 42, null],
    ["src/model.ts:42:7", "src/model.ts", 42, 7],
    ["src/model.ts#L42", "src/model.ts", 42, null],
    ["src/model.ts#L42-L50", "src/model.ts", 42, null],
    ["src/model.ts(42,7)", "src/model.ts", 42, 7],
    ["src/model.ts(42, 7):", "src/model.ts", 42, 7],
    ["model.ts:42:", "model.ts", 42, null],
    ["src/model.ts:42:7:", "src/model.ts", 42, 7],
    ["model.ts:", "model.ts", null, null],
    ["model.ts", "model.ts", null, null],
    ["model.ts:0", "model.ts:0", null, null],
    ["ext:42", "ext:42", null, null],
    ["", "", null, null],
    [":", ":", null, null],
  ])("reads %j", (typed, text, line, column) => {
    expect(parseFileTarget(typed)).toEqual({ text, line, column });
  });

  it("opens the file at its line", () => {
    const select = vi.spyOn(repoStore, "selectFilePath").mockImplementation(() => {});
    const tab = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    openFile("a.ts", 12, 3);
    expect(get(revealRequest)).toMatchObject({ path: "a.ts", line: 12, column: 3 });
    expect(select).toHaveBeenCalledWith("a.ts");
    expect(tab).toHaveBeenCalledWith("code", "explorer");
  });
});

describe("file rows", () => {
  it("carry the index's marks to the name and the path", () => {
    const [item] = fileItems("/r", { hits: [{ path: "src/model.ts", score: 1, positions: [0, 4, 5], reason: "recent" }], total: 1, indexed: 1, corrected: null, stale: false }, { text: "smo", line: 9, column: null });
    expect(item).toMatchObject({ id: "file:/r:src/model.ts", label: "model.ts", labelMarks: [0, 1], descriptionMarks: [0, 4, 5], description: "src/model.ts:9", category: "Recent", copy: { text: "src/model.ts:9" } });
  });

  it("are remembered per repository", () => {
    const history = new Map([["file:/r:old.ts", { count: 9, lastUsed: 1 }], ["file:/r:new:1.ts", { count: 1, lastUsed: 2 }], ["file:/rest:x", { count: 1, lastUsed: 3 }], ["push", { count: 1, lastUsed: 4 }]]);
    expect(filesFromHistory(history, "/r")).toEqual(["new:1.ts", "old.ts"]);
  });

  it("show a blank matching line as something", () => {
    expect(textItems("/r", [{ path: "a", line: 1, column: 1, text: "   ", text_clipped: false }])[0].label).toBe("(blank)");
  });
});

describe("the mixed list", () => {
  const files = (count: number, best: number) => ({ items: Array.from({ length: Math.min(count, 8) }, (_, i) => row(`f${i}`)), total: count, best });

  it("puts the kind with the best match first, and what arrives late last", () => {
    const late = { symbols: [row("s")], matches: [row("t")] };
    expect(groups(composeMixed(sources({ commands: ranking(1, 1000, "c"), files: files(1, 700), ...late })))).toEqual(["Commands", "Files", "Symbols", "Text in files"]);
    expect(groups(composeMixed(sources({ commands: ranking(1, 600, "c"), files: files(1, 1200), ...late })))).toEqual(["Files", "Commands", "Symbols", "Text in files"]);
    // Named like a file.
    expect(groups(composeMixed(sources({ text: "model.ts", commands: ranking(1, 1000, "c"), files: files(1, 600) })))[0]).toBe("Files");
  });

  it("drops guesses at a command beside something with that very name", () => {
    const scattered = ranking(2, 420, "c");
    expect(groups(composeMixed(sources({ commands: scattered, files: files(1, 1000) })))).toEqual(["Files"]);
    expect(groups(composeMixed(sources({ commands: scattered, files: files(1, 400) })))).toEqual(["Commands", "Files"]);
    expect(groups(composeMixed(sources({ commands: { ...ranking(1, 500, "c"), corrected: "push" }, branches: ranking(1, 900, "b") })))).toEqual(["Branches"]);
  });

  it("never moves a row above it when a slow answer lands", () => {
    const quick = { commands: ranking(9, 900, "c"), files: files(20, 950), branches: ranking(2, 800, "b") };
    const before = composeMixed(sources(quick));
    const after = composeMixed(sources({ ...quick, symbols: [row("s")], matches: [row("t")] }));
    expect(after.slice(0, before.length).map(({ id }) => id)).toEqual(before.map(({ id }) => id));
  });

  it("offers the rest of a kind it cut short, keeping the query", async () => {
    const more = vi.fn();
    const list = composeMixed(sources({ files: files(1234, 900), commands: ranking(MIXED_LIMITS.commands, 500, "c"), more }));
    const rest = list.filter(({ id }) => id.startsWith("more:"));
    expect(rest.map(({ label }) => label)).toEqual(["All 1,234 matching files…"]);
    await rest[0].action();
    expect(more).toHaveBeenCalledWith("files");
    expect(rest[0].keepOpen).toBe(true);
  });

  it("knows a path and a symbol by their shape", () => {
    expect(["a/b", "model.ts", ".env"].every(looksLikePath)).toBe(true);
    expect(["open settings", "etc."].some(looksLikePath)).toBe(false);
    expect(["rankItems", "Foo::bar", "größe"].every(looksLikeSymbol)).toBe(true);
    expect(["ab", "two words", "9lives", "*.ts"].some(looksLikeSymbol)).toBe(false);
  });
});

describe("before anything is typed", () => {
  const base = { currentPath: "/r", statuses: [], conflictedCount: 0, stagedCount: 0, operation: {}, branches: [], currentBranch: "main", defaultBranch: "main", selectedFilePath: null } as never as Parameters<typeof suggestedCommands>[0];
  const edited = { is_staged: false, status_code: "M" };
  const staged = { is_staged: true, status_code: "M" };
  const ids = (extra: object) => suggestedCommands({ ...base, ...extra }, null).map(({ id }) => id);

  it("suggests what the repository's state calls for, with the reason", () => {
    expect(ids({})).toEqual([]);
    expect(ids({ currentPath: null })).toEqual(["open_repo", "clone_repo"]);
    expect(ids({ conflictedCount: 2, statuses: [staged, staged], stagedCount: 2 })).toEqual(["work:conflicts", "quick_commit"]);
    const on = (ahead_count: number, behind_count: number) => [{ name: "topic", is_current: true, is_remote: false, ahead_count, behind_count }];
    expect(ids({ statuses: [edited], currentBranch: "topic", branches: on(0, 3) })).toEqual(["quick_commit", "stage_all", "pull", "checkout_default"]);
    expect(ids({ branches: on(1, 0) })).toEqual(["push"]);
    // Diverged: git refuses a plain pull and a push alike.
    expect(ids({ branches: on(1, 3) })).toEqual(["pull-rebase"]);
    // Partly staged is not staged.
    expect(ids({ statuses: [{ is_staged: true, status_code: "MM" }], stagedCount: 1 })).toEqual(["quick_commit", "stage_all"]);
    // A default nothing names is the backend's guess.
    expect(ids({ currentBranch: "topic", defaultBranch: "alpha" })).toEqual([]);
    expect(ids({ currentBranch: "topic", defaultBranch: "alpha", branches: [{ name: "origin/alpha", is_remote: true }] })).toEqual(["checkout_default"]);
    expect(ids({ currentBranch: null })).toEqual(["new_branch"]);
    expect(suggestedCommands({ ...base, statuses: [edited] as never }, null)[0].reason).toBe("1 uncommitted file");
  });

  it("offers only what can run, a handful at most", () => {
    const busy = { ...base, conflictedCount: 1, statuses: [edited, edited] as never, currentBranch: "topic", selectedFilePath: "a.ts", branches: [{ is_current: true, is_remote: false, ahead_count: 1, behind_count: 1 }] as never };
    const all = suggestedCommands(busy, null).map(({ id }) => row(id));
    expect(suggestionRows(all, busy)).toHaveLength(MAX_SUGGESTIONS);
    expect(suggestionRows(all.map((item) => ({ ...item, disabledReason: "no" })), busy)).toEqual([]);
  });

  it("lists every command exactly once, whatever it was grouped under", () => {
    const commands = ["a", "b", "c", "d"].map((id) => row(id, id === "c" ? { disabledReason: "no" } : {}));
    const history = new Map([["b", { count: 1, lastUsed: Date.now() }], ["a", { count: 1, lastUsed: Date.now() }], ["c", { count: 1, lastUsed: Date.now() }]]);
    const list = composeStart([commands[0]], [row("file")], commands, history);
    expect(list.map(({ id, group }) => `${group}: ${id}`)).toEqual(["Suggested now: a", "Recently used: b", "Files you are working on: file", "All commands: d", "All commands: c"]);
  });
});

describe("branch rows", () => {
  const branch = (name: string, current = false) => ({ name, is_current: current, is_remote: false, last_author: "Ana", last_summary: "Index files" });
  const state = { ...get(repoStore), currentPath: "/repo", branches: [branch("feature/search"), branch("main", true)] } as unknown as Parameters<typeof branchItems>[0];

  it("say which pull request a branch is the head of, and are found by its title", () => {
    const rows = branchItems(state, ({ name }) => (name === "feature/search" ? { number: 12, title: "Faster lookup" } : null));
    expect(rows.map(({ description, keywords }) => [description, keywords])).toEqual([
      ["#12 · Ana · Index files", "Faster lookup"],
      ["Current branch", undefined],
    ]);
    expect(branchItems(state)[0].description).toBe("Ana · Index files");
  });
});
