// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import type { OpenReposResult } from "../repos/tabActions";
import {
  createImportRun, groupPlans, importRows, openSummary, saveGroups, waitingReason,
  type GroupPlan, type SaveGroupsIO,
} from "./workspaceImportRun";
import type { ImportedRepoEntry } from "./platformOps";

/** `group` is the file that defines it: "/w/backend.code-workspace" is the group "backend". */
const entry = (path: string, source: string, group: string | null = null, exists = true): ImportedRepoEntry => ({
  path, source, exists,
  name: path.split("/").pop() ?? path,
  group: group && (group.split("/").pop() ?? "").replace(".code-workspace", ""),
  group_id: group,
});
const BACKEND = "/w/backend.code-workspace";
const plan = (name: string, paths: string[], failed: string[] = []): GroupPlan => ({ id: `/w/${name}`, name, paths, failed });

function io(trusted: readonly string[], existing: readonly string[] = []) {
  const saved: string[][] = [];
  const approved = new Set(trusted);
  const names = [...existing];
  const asked: string[] = [];
  let broken = false;
  const port: SaveGroupsIO = {
    isTrusted: async (path) => { asked.push(path); return approved.has(path); },
    workspaces: async () => names.map((name, position) => ({ name, position })),
    save: async (plans) => {
      if (broken) return { created: [], skipped: [], failed: plans.map((item) => ({ name: item.name, error: "busy" })) };
      saved.push(...plans.map((item) => [item.name, ...item.paths]));
      names.push(...plans.map((item) => item.name));
      return { created: plans.map((item) => ({ name: item.name, repositories: item.paths.length })), skipped: [], failed: [] };
    },
  };
  return { port, saved, approved, asked, breakSaves: (next: boolean) => (broken = next) };
}

/** Opens everything but the named folders. */
const opener = (failing: readonly string[] = []) => async (entries: readonly { path: string }[]): Promise<OpenReposResult> => ({
  opened: entries.filter((item) => !failing.includes(item.path)).map((item) => ({ path: item.path, needsTrust: false })),
  alreadyOpen: [],
  failed: entries.filter((item) => failing.includes(item.path)).map((item) => ({ path: item.path, error: "gone" })),
});

describe("importRows", () => {
  it("lists a folder once, with every tool and group that has it", () => {
    const rows = importRows([
      entry("/code/api", "vscode", BACKEND),
      entry("/code/api", "vscode", "/w/everything.code-workspace"),
      entry("/code/api", "cursor", BACKEND),
      entry("/code/web", "gitkraken"),
    ]);
    expect(rows.map((row) => [row.path, row.sources, row.groups.map((group) => group.name)])).toEqual([
      ["/code/api", ["vscode", "cursor"], ["backend", "everything"]],
      ["/code/web", ["gitkraken"], []],
    ]);
  });

  it("shows the name someone gave a folder, whichever tool has it", () => {
    const named = { ...entry("/code/api", "github_desktop"), name: "API service" };
    const plain = entry("/code/api", "claude_code");
    expect(importRows([plain, named]).map((row) => row.name)).toEqual(["API service"]);
    expect(importRows([named, plain]).map((row) => row.name)).toEqual(["API service"]);
  });

  it("keeps two files that use one name as two groups with two names", () => {
    const rows = importRows([
      entry("/a/one", "vscode", "/work/a/project.code-workspace"),
      entry("/b/one", "vscode", "/work/b/project.code-workspace"),
      entry("/c/one", "vscode", "/other/b/Project.code-workspace"),
    ]);
    const plans = groupPlans(rows);
    expect(plans.map((item) => [item.name, item.paths])).toEqual([
      ["project (a)", ["/a/one"]],
      ["project (b)", ["/b/one"]],
      ["Project (b) 2", ["/c/one"]],
    ]);
  });

  it("does not cut a long name, which would merge two groups", () => {
    const long = "acme-platform-services-production-europe";
    const plans = groupPlans(importRows([
      entry("/code/a", "vscode", `/w/${long}-frontend.code-workspace`),
      entry("/code/b", "vscode", `/w/${long}-backend.code-workspace`),
    ]));
    expect(plans.map((item) => item.name)).toEqual([`${long}-frontend`, `${long}-backend`]);
  });
});

describe("saveGroups", () => {
  it("saves a complete group and holds back, whole, one with an unapproved member", async () => {
    const h = io(["/code/api", "/code/web"]);
    const result = await saveGroups([plan("backend", ["/code/api", "/code/db"]), plan("web", ["/code/web"])], false, h.port);
    expect(h.saved).toEqual([["web", "/code/web"]]);
    expect(result.waiting.map((item) => [item.plan.name, item.untrusted])).toEqual([["backend", ["/code/db"]]]);
  });

  it("treats a trust answer it could not read as no approval", async () => {
    const h = io([]);
    const result = await saveGroups([plan("web", ["/code/web"])], false, { ...h.port, isTrusted: async () => { throw new Error("busy"); } });
    expect(result.waiting.map((item) => item.untrusted)).toEqual([["/code/web"]]);
    expect(h.saved).toEqual([]);
  });

  it("asks for no trust for a group whose name is taken", async () => {
    const h = io([], ["Backend"]);
    const result = await saveGroups([plan("backend", ["/code/api"])], false, h.port);
    expect(result.waiting).toEqual([]);
    expect(result.report.skipped.map((item) => item.name)).toEqual(["backend"]);
    expect(h.asked).toEqual([]);
  });
});

describe("createImportRun", () => {
  const rows = importRows([
    entry("/code/api", "vscode", BACKEND),
    entry("/code/db", "vscode", BACKEND),
    entry("/code/web", "vscode", "/w/web.code-workspace"),
  ]);
  const only = (...paths: string[]) => rows.filter((row) => paths.includes(row.path));

  it("keeps a waiting group through a later run and saves it once it is approved", async () => {
    const h = io(["/code/web"]);
    const run = createImportRun();
    await run.open(only("/code/api", "/code/db"), true, { openRepos: opener(), save: h.port });
    await run.open(only("/code/web"), true, { openRepos: opener(), save: h.port });
    expect(h.saved).toEqual([["web", "/code/web"]]);
    expect(get(run).waiting.map((item) => item.plan.paths)).toEqual([["/code/api", "/code/db"]]);
    h.approved.add("/code/api").add("/code/db");
    await run.saveWaiting(h.port);
    expect(h.saved.at(-1)).toEqual(["backend", "/code/api", "/code/db"]);
    expect(get(run).waiting).toEqual([]);
  });

  it("waits for a member that did not open, and includes it when the retry works", async () => {
    const h = io(["/code/api", "/code/db"]);
    const run = createImportRun();
    await run.open(only("/code/api", "/code/db"), true, { openRepos: opener(["/code/db"]), save: h.port });
    expect(h.saved).toEqual([]);
    expect(waitingReason(get(run).waiting[0]!)).toContain("1 folder couldn't be opened");
    await run.open(only("/code/db"), true, { openRepos: opener(), save: h.port });
    expect(h.saved).toEqual([["backend", "/code/api", "/code/db"]]);
  });

  it("leaves that member out when the person saves without it", async () => {
    const h = io(["/code/api"]);
    const run = createImportRun();
    await run.open(only("/code/api", "/code/db"), true, { openRepos: opener(["/code/db"]), save: h.port });
    await run.saveWaiting(h.port);
    expect(h.saved).toEqual([["backend", "/code/api"]]);
  });

  it("keeps a group whose save failed, to try again", async () => {
    const h = io(["/code/web"]);
    const run = createImportRun();
    h.breakSaves(true);
    await run.open(only("/code/web"), true, { openRepos: opener(), save: h.port });
    expect(get(run).waiting.map(waitingReason)).toEqual(["saving it failed"]);
    h.breakSaves(false);
    await run.saveWaiting(h.port);
    expect(h.saved).toEqual([["web", "/code/web"]]);
  });

  it("keeps the groups when the workspaces cannot be read", async () => {
    const h = io(["/code/web"]);
    const run = createImportRun();
    await run.open(only("/code/web"), true, { openRepos: opener(), save: { ...h.port, workspaces: async () => { throw new Error("locked"); } } });
    expect(get(run)).toMatchObject({ running: false, error: "Workspaces not saved: locked" });
    expect(get(run).waiting).toHaveLength(1);
  });

  it("saves no workspace when groups are not kept", async () => {
    const h = io(["/code/web"]);
    const run = createImportRun();
    const openRepos = vi.fn(opener());
    await run.open(only("/code/web"), false, { openRepos, save: h.port });
    expect(openRepos.mock.calls[0]![0]).toEqual([{ path: "/code/web", group: null }]);
    expect(h.saved).toEqual([]);
  });
});

describe("openSummary", () => {
  it("counts what opened, what already was, and what will ask", () => {
    expect(openSummary({ opened: [{ path: "/a", needsTrust: true }, { path: "/b", needsTrust: false }], alreadyOpen: ["/c"], failed: [] }))
      .toBe("Opened 2 repositories. 1 was already open. 1 asks for your trust when you open its tab.");
    expect(openSummary({ opened: [{ path: "/a", needsTrust: false }], alreadyOpen: [], failed: [] })).toBe("Opened 1 repository.");
  });
});
