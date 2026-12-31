// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pins the branch list's grouping, filtering and row order in a corpus the
 * native sidebar also runs (`crates/waylode-gpui-views/tests/sidebar_parity.rs`).
 * After an intended change here, rewrite the corpus and run the other half:
 *
 *   UPDATE_SIDEBAR_PARITY=1 bunx vitest run src/lib/branches/sidebarParityFixtures.test.ts
 *   cargo test --manifest-path crates/waylode-gpui-views/Cargo.toml --test sidebar_parity
 *
 * Names are ASCII: the native half has no collation tables for other scripts.
 */

import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { hasUnstagedChanges } from "../files/fileStatus";
import { flattenRows } from "./flattenRows";
import { branchLeafName, countFolder, filterBranchSections, groupBranches } from "./groupBranches";
import type { BranchFilterTab, BranchInfo, BranchSection, TagInfo } from "./types";

const CORPUS = fileURLToPath(new URL("../../../crates/waylode-gpui-views/fixtures/sidebar-parity-fixtures.json", import.meta.url));
const NOW = 1_800_000_000;
const DAY = 86_400;

function random(seed: number): () => number {
  let state = Math.imul(seed, 0x9e3779b1) >>> 0;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

const PARTS = ["feat", "Feat", "fix", "a", "B", "b", "x-1", "x_1", "x.1", "x1", "x10", "x2", "release", "2026", "#7", "user@host", "wip+try", ...[..."!\"$%&'(),;<=>]`{|}_-.#@+"].flatMap((sign) => [`k${sign}m`, `k${sign}`])];
const TABS: BranchFilterTab[] = ["all", "local", "remote", "pinned", "active", "stale", "tags"];
const QUERIES = ["", "", "feat", " FIX ", "x1", "fx", "origin", "tags", "ada", "zzz", "rel/2", "local"];

function sample(seed: number) {
  const next = random(seed);
  const chance = (p: number) => next() < p;
  const pick = <T>(from: readonly T[]): T => from[Math.floor(next() * from.length)];
  const seen = new Set<string>();
  const branches: BranchInfo[] = [];
  for (let i = 0; i < Math.floor(next() * 22); i += 1) {
    const remote = chance(0.4) ? pick(["origin", "up/stream", "Fork"]) : null;
    const path = Array.from({ length: 1 + Math.floor(next() * 3) }, () => pick(PARTS)).join(chance(0.05) ? "//" : "/");
    const name = remote && chance(0.95) ? `${remote}/${path}` : path;
    if (seen.has(`${remote}:${name}`)) continue;
    seen.add(`${remote}:${name}`);
    branches.push({
      name, is_current: !remote && chance(0.1), is_remote: remote !== null, remote_name: remote, tip_commit_id: `${seed}-${i}`,
      ahead_count: 0, behind_count: 0, is_default: chance(0.1), is_gone: false,
      last_commit_timestamp: chance(0.1) ? 0 : NOW - Math.floor(next() * 180) * DAY,
      last_author: pick(["Ada", "Lin"]), last_summary: pick(["Fix the list", "Add x", ""]),
      commits_ahead_of_base: 0, commits_behind_base: 0, additions: 0, deletions: 0, files_changed: 0,
    });
  }
  const tags = [...new Set(Array.from({ length: Math.floor(next() * 12) }, () => `v${pick(PARTS)}`))].map((name): TagInfo => ({
    name, commit_id: "c", message: chance(0.5) ? pick(["First release", "Ada's"]) : null, commits_ahead_of_base: 0, commits_behind_base: 0,
  }));
  const pinned = branches.filter(() => chance(0.15)).map((branch) => branch.name);
  const views = Array.from({ length: 6 }, () => ({ query: pick(QUERIES), tab: pick(TABS), toggled: chance(0.5) }));
  return { branches, tags, pinned, views };
}

/** Every section and folder id, so a view can open what starts closed and close every other one. */
function ids(sections: readonly BranchSection[]): string[] {
  const walk = (folders: BranchSection["folders"]): string[] => folders.flatMap((folder) => [folder.id, ...walk(folder.folders)]);
  return sections.flatMap((section) => [section.id, ...walk(section.folders)]);
}

function answer({ branches, tags, pinned, views }: ReturnType<typeof sample>) {
  const sections = groupBranches(branches, tags, new Set(pinned));
  return views.map(({ query, tab, toggled }) => {
    const folds = toggled ? Object.fromEntries(ids(sections).map((id, i) => [id, i % 3 !== 0])) : {};
    const rows = flattenRows(filterBranchSections(sections, query, tab, NOW), (id, kind) =>
      id in folds ? !folds[id] : kind === "remote" || kind === "tags");
    return {
      folds,
      rows: rows.map((row) => {
        if (row.kind === "section-header") return ["section", row.section.label, row.section.branchCount];
        if (row.kind === "folder-header") return ["folder", row.depth, row.folderId, countFolder(row.folder)];
        if (row.kind === "tag") return ["tag", row.tag.name];
        return ["branch", row.depth, row.branch.name, branchLeafName(row.branch)];
      }),
    };
  });
}

function buildCorpus() {
  const codes = ["M ", " M", "MM", "A ", "AM", "??", "?", "M", "D ", " D", "R ", "UU", ""];
  return {
    now: NOW,
    lists: Array.from({ length: 80 }, (_, seed) => {
      const input = sample(seed + 1);
      return { input, expected: answer(input) };
    }),
    unstaged: codes.flatMap((code) => [true, false].map((staged) => [code, staged, hasUnstagedChanges({ status_code: code, is_staged: staged })])),
  };
}

describe("the corpus the native sidebar runs", () => {
  const corpus = JSON.parse(JSON.stringify(buildCorpus())) as ReturnType<typeof buildCorpus>;
  if (process.env.UPDATE_SIDEBAR_PARITY) writeFileSync(CORPUS, `${JSON.stringify(corpus)}\n`);
  const stored = JSON.parse(readFileSync(CORPUS, "utf8")) as ReturnType<typeof buildCorpus>;

  it("is what this code answers", () => {
    expect(stored).toEqual(corpus);
  });

  it("covers every kind of row, and filters that narrow", () => {
    const rows = corpus.lists.flatMap((list) => list.expected.flatMap((view) => view.rows));
    for (const kind of ["section", "folder", "branch", "tag"]) expect(rows.filter((row) => row[0] === kind).length).toBeGreaterThan(50);
    const empty = corpus.lists.flatMap((list) => list.expected).filter((view) => view.rows.length === 0).length;
    expect(empty).toBeGreaterThan(20);
    expect(empty).toBeLessThan(300);
  });
});
