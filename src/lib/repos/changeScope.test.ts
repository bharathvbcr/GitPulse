import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ChangeKind, RepoChange } from "./events";
import {
  CHANGE_KIND_RULES,
  CHANGE_KINDS,
  planRepoChange,
  readRepoChange,
  routeRepoChange,
  type RepoChangePlan,
} from "./changeScope";

const REPO = "/repos/app";

function change(kinds: ChangeKind[], paths: string[] = []): RepoChange {
  return { kinds, paths, paths_truncated: false };
}

function route(touched: RepoChange | null, blocked = false, path: string | null = REPO) {
  const calls: string[] = [];
  routeRepoChange(path ?? undefined, touched, blocked, {
    repoState: (repo, given, plan) =>
      calls.push(`state:${repo ?? "current"}:${given === touched}:${plan.hydrationFacet}`),
    metrics: (repo, given) => calls.push(`metrics:${repo}:${given === touched}`),
    codeIndex: (repo) => calls.push(`index:${repo}`),
    docs: (repo) => calls.push(`docs:${repo}`),
  });
  return calls;
}

describe("routing a repository change to the views that depend on it", () => {
  it("a fetch refreshes repository state but neither the code index nor the documents", () => {
    expect(route(change(["refs", "objects"]))).toEqual([
      `state:${REPO}:true:branches`, `metrics:${REPO}:true`,
    ]);
  });

  it("a refs-only event refreshes repository state with branches facet and skips file-derived views", () => {
    expect(route(change(["refs"]))).toEqual([`state:${REPO}:true:branches`]);
  });

  it("a source edit reaches the code index but not the document vault", () => {
    expect(route(change(["worktree"], ["src"]))).toEqual([
      `state:${REPO}:true:status`, `metrics:${REPO}:true`, `index:${REPO}`,
    ]);
  });

  it("a document edit reaches the vault", () => {
    expect(route(change(["worktree", "documents"], ["README.md"]))).toEqual([
      `state:${REPO}:true:status`, `metrics:${REPO}:true`, `index:${REPO}`, `docs:${REPO}`,
    ]);
  });

  it("an index write may have rewritten any tracked file, so it reaches every content view", () => {
    for (const kinds of [["index"], ["ignore"]] as ChangeKind[][]) {
      expect(route(change(kinds))).toEqual([
        `state:${REPO}:true:status`, `metrics:${REPO}:true`, `index:${REPO}`, `docs:${REPO}`,
      ]);
    }
  });

  it("an unknown change, or none, refreshes every view", () => {
    const all = [`state:${REPO}:true:all`, `metrics:${REPO}:true`, `index:${REPO}`, `docs:${REPO}`];
    expect(route(change(["config", "unknown"]))).toEqual(all);
    expect(route(null)).toEqual(all);
  });

  it("a repository awaiting trust refreshes its state and nothing derived from its files", () => {
    expect(route(change(["worktree", "documents"]), true)).toEqual([`state:${REPO}:true:status`]);
  });

  it("a pathless event still refreshes the current repository's state", () => {
    expect(route(change(["worktree"]), false, null)).toEqual(["state:current:true:status"]);
  });
});

describe("unified change planner", () => {
  const ALL_DOMAINS = ["status", "branches", "metadata", "graph"];

  it("maps every ChangeKind explicitly in CHANGE_KIND_RULES", () => {
    expect(Object.keys(CHANGE_KIND_RULES).sort()).toEqual([...CHANGE_KINDS].sort());
    for (const kind of CHANGE_KINDS) {
      const plan = planRepoChange(change([kind]));
      expect(plan.invalidatedDomains.length).toBeGreaterThan(0);
    }
  });

  it("plans individual change kinds with exact facet, domains, and view flags", () => {
    const cases: Array<[ChangeKind[], RepoChangePlan]> = [
      [["worktree"], { hydrationFacet: "status", invalidatedDomains: ["status"], codeIndex: true, docs: false, metrics: true }],
      [["index"], { hydrationFacet: "status", invalidatedDomains: ["status"], codeIndex: true, docs: true, metrics: true }],
      [["documents"], { hydrationFacet: "status", invalidatedDomains: ["status"], codeIndex: false, docs: true, metrics: false }],
      [["ignore"], { hydrationFacet: "status", invalidatedDomains: ["status"], codeIndex: true, docs: true, metrics: true }],
      [["refs"], { hydrationFacet: "branches", invalidatedDomains: ["branches", "graph"], codeIndex: false, docs: false, metrics: false }],
      [["objects"], { hydrationFacet: "branches", invalidatedDomains: ["branches", "graph"], codeIndex: false, docs: false, metrics: true }],
      [["git_state"], { hydrationFacet: "branches", invalidatedDomains: ["branches", "metadata", "graph"], codeIndex: false, docs: false, metrics: true }],
      [["config"], { hydrationFacet: "metadata", invalidatedDomains: ["metadata"], codeIndex: false, docs: false, metrics: false }],
      [["unknown"], { hydrationFacet: "all", invalidatedDomains: ALL_DOMAINS as RepoChangePlan["invalidatedDomains"], codeIndex: true, docs: true, metrics: true }],
    ];
    for (const [kinds, expected] of cases) {
      expect(planRepoChange(change(kinds)), kinds.join(",")).toEqual(expected);
    }
  });

  it("merges multi-kind changes and falls back to full plan for null, empty, or unrecognized kinds", () => {
    expect(planRepoChange(change(["worktree", "refs"]))).toEqual({
      hydrationFacet: "all",
      invalidatedDomains: ["status", "branches", "graph"],
      codeIndex: true,
      docs: false,
      metrics: true,
    });
    const full = {
      hydrationFacet: "all",
      invalidatedDomains: ALL_DOMAINS,
      codeIndex: true,
      docs: true,
      metrics: true,
    };
    expect(planRepoChange(null)).toEqual(full);
    expect(planRepoChange(undefined)).toEqual(full);
    expect(planRepoChange({ kinds: [], paths: [], paths_truncated: false })).toEqual(full);
    expect(
      planRepoChange({ kinds: ["submodules" as ChangeKind], paths: [], paths_truncated: false }),
    ).toEqual(full);
  });

  it("App.svelte forwards RepoChange from routeRepoChange into repoStore.handleRepoChanged", () => {
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    expect(app).toMatch(/repoState:\s*\(\s*repo\s*,\s*touched\s*\)\s*=>\s*void\s+repoStore\.handleRepoChanged\(\s*repo\s*,\s*touched\s*\)/);
  });
});

describe("the kind list is the watcher's", () => {
  it("names every ChangeKind variant the Rust watcher can emit, and no other", () => {
    // Transcribed, so derived here rather than trusted: a variant added in Rust
    // and missed here would make every event carrying it read as no
    // information — safe, but every view would refresh on it forever.
    const rust = readFileSync(new URL("../../../src-tauri/src/watcher/mod.rs", import.meta.url), "utf8");
    const body = /pub enum ChangeKind \{([\s\S]*?)\n\}/.exec(rust)?.[1];
    expect(body, "ChangeKind not found in watcher/mod.rs").toBeDefined();
    const variants = [...(body ?? "").matchAll(/^\s{4}([A-Z][A-Za-z]*),$/gm)].map((m) =>
      m[1].replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase(),
    );
    expect(variants.length).toBeGreaterThan(0);
    expect([...CHANGE_KINDS].sort()).toEqual(variants.sort());
  });
});

describe("reading the change off the wire", () => {
  it("accepts the watcher's shape", () => {
    expect(readRepoChange({ kinds: ["refs", "documents"], paths: ["a.md"], paths_truncated: true }))
      .toEqual({ kinds: ["refs", "documents"], paths: ["a.md"], paths_truncated: true });
  });

  it("treats anything it cannot trust as no information, which refreshes everything", () => {
    for (const hostile of [
      undefined,
      null,
      "refs",
      {},
      { kinds: [], paths: [], paths_truncated: false },
      // A kind a newer backend added: this build does not know what it
      // touches, so it must not guess that nothing depends on it.
      { kinds: ["submodules"], paths: [], paths_truncated: false },
      { kinds: ["refs"], paths: [1], paths_truncated: false },
      { kinds: ["refs"], paths: [], paths_truncated: "no" },
    ]) {
      expect(readRepoChange(hostile)).toBeNull();
    }
  });
});
