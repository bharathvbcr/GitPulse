// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Research study registry and numeric-prefix uniqueness contract.
 *
 * `docs/research/` contains frozen/preregistered study reports that must never
 * be renamed or edited in place. Two historical studies share the `009-`
 * prefix (`009-semantic-collision-prediction.md` and
 * `009-speculative-merge-train-config-governor-quarantine.md`) and are
 * canonically disambiguated as `009a` and `009b` in `docs/research/INDEX.md`.
 *
 * This CI contract ensures:
 * 1. `docs/research/INDEX.md` lists every study file and disambiguates `009a` / `009b`.
 * 2. No new duplicate numeric prefixes are introduced under `docs/research/`.
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const RESEARCH_DIR = path.join(REPO_ROOT, "docs", "research");
const INDEX_PATH = path.join(RESEARCH_DIR, "INDEX.md");

/**
 * Exact grandfathered legacy `009-` collision pair preserved verbatim because
 * frozen study reports under `docs/research/` are immutable.
 */
const GRANDFATHERED_009_FILES = new Set([
  "009-semantic-collision-prediction.md",
  "009-speculative-merge-train-config-governor-quarantine.md",
]);

/**
 * Finds duplicate numeric study prefixes (e.g. `011-a.md` and `011-b.md`)
 * while allowing only the exact grandfathered frozen `009-` pair.
 */
export function findDuplicateNumericPrefixes(filenames: string[]): Array<{
  prefix: string;
  files: string[];
}> {
  const byPrefix = new Map<string, string[]>();
  for (const name of [...filenames].sort()) {
    const match = /^(\d+)-.+\.md$/.exec(name);
    if (!match) continue;
    const prefix = match[1];
    const list = byPrefix.get(prefix) ?? [];
    list.push(name);
    byPrefix.set(prefix, list);
  }

  const duplicates: Array<{ prefix: string; files: string[] }> = [];
  for (const [prefix, files] of byPrefix.entries()) {
    if (files.length <= 1) continue;
    if (
      prefix === "009" &&
      files.length === GRANDFATHERED_009_FILES.size &&
      files.every((f) => GRANDFATHERED_009_FILES.has(f))
    ) {
      continue;
    }
    duplicates.push({ prefix, files });
  }
  return duplicates;
}

describe("docs/research/INDEX.md and study numeric prefix uniqueness", () => {
  it("disambiguates 009a and 009b in docs/research/INDEX.md and indexes all study files", () => {
    expect(existsSync(INDEX_PATH), "docs/research/INDEX.md must exist").toBe(true);
    const index = readFileSync(INDEX_PATH, "utf8");

    expect(index).toMatch(/`009a`[^\n]*`009-semantic-collision-prediction\.md`/);
    expect(index).toMatch(
      /`009b`[^\n]*`009-speculative-merge-train-config-governor-quarantine\.md`/,
    );
    expect(index).toContain("research-speculative-train");
    expect(index).toContain("WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1");

    const studyFiles = readdirSync(RESEARCH_DIR)
      .filter((name) => /^\d+-.+\.md$/.test(name))
      .sort();
    expect(studyFiles.length).toBeGreaterThanOrEqual(5);
    for (const file of studyFiles) {
      expect(index, `INDEX.md must reference ${file}`).toContain(file);
    }
  });

  it("rejects duplicate numeric prefixes for new study files in docs/research/", () => {
    const studyFiles = readdirSync(RESEARCH_DIR).filter((name) => /^\d+-.+\.md$/.test(name));
    expect(findDuplicateNumericPrefixes(studyFiles)).toEqual([]);
  });

  it("validator fails on any new duplicate numeric prefix or third 009- file", () => {
    expect(
      findDuplicateNumericPrefixes([
        "007-automatic-compare-and-merge-patch-fusion.md",
        "009-semantic-collision-prediction.md",
        "009-speculative-merge-train-config-governor-quarantine.md",
        "011-alpha.md",
        "011-beta.md",
      ]),
    ).toEqual([{ prefix: "011", files: ["011-alpha.md", "011-beta.md"] }]);

    expect(
      findDuplicateNumericPrefixes([
        "009-semantic-collision-prediction.md",
        "009-speculative-merge-train-config-governor-quarantine.md",
        "009-third-collision.md",
      ]),
    ).toEqual([
      {
        prefix: "009",
        files: [
          "009-semantic-collision-prediction.md",
          "009-speculative-merge-train-config-governor-quarantine.md",
          "009-third-collision.md",
        ],
      },
    ]);
  });
});
