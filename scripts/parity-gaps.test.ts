// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { loadMatrix, loadOwners, validateOwners } from "./parity-matrix.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const GAPS_PATH = path.join(REPO_ROOT, "docs", "parity", "GAPS.md");
const ADVANTAGES_PATH = path.join(REPO_ROOT, "docs", "parity", "ADVANTAGES.md");
const WORKFLOW_PATH = path.join(REPO_ROOT, ".github", "workflows", "parity-recheck.yml");

const gapsDoc = readFileSync(GAPS_PATH, "utf8");
const advantagesDoc = readFileSync(ADVANTAGES_PATH, "utf8");

/** Splits a Markdown document into `## Heading` sections. */
function sectionsByH2(markdown: string): Map<string, string> {
  const sections = new Map<string, string>();
  const matches = [...markdown.matchAll(/^## (.+)$/gm)];
  for (let i = 0; i < matches.length; i += 1) {
    const title = matches[i]![1]!.trim();
    const start = matches[i]!.index!;
    const end = i + 1 < matches.length ? matches[i + 1]!.index! : markdown.length;
    sections.set(title, markdown.slice(start, end));
  }
  return sections;
}

/** Paths cited in GAPS.md that belong to external upstream repositories, not GitPulse. */
const EXTERNAL_CITED_PATHS = new Set(["docs/user/updating.md"]);

/** Extracts backtick-quoted repository file paths from Markdown text. */
function citedRepoPaths(markdown: string): string[] {
  const paths = new Set<string>();
  const pattern = /`((?:src-tauri|src|docs|scripts|wiki|plugins|\.github)\/[A-Za-z0-9._/-]+)`/g;
  for (const match of markdown.matchAll(pattern)) {
    const candidate = match[1]!;
    if (candidate.endsWith("/") || EXTERNAL_CITED_PATHS.has(candidate)) continue;
    paths.add(candidate);
  }
  return [...paths].sort();
}

describe("docs/parity/GAPS.md and owners.json integrity", () => {
  it("validates owners.json against criteria.json and matches GAPS.md section headers", () => {
    const { criteria } = loadMatrix();
    const owners = loadOwners();
    expect(owners).toBeDefined();
    expect(validateOwners(owners, criteria)).toEqual([]);

    const sections = sectionsByH2(gapsDoc);
    for (const [areaId, entry] of Object.entries<any>(owners.areas)) {
      if (!entry.gapsSection) continue;
      const body = sections.get(entry.gapsSection);
      expect(body, `GAPS.md missing section '## ${entry.gapsSection}' for area '${areaId}'`).toBeDefined();
      if (entry.loopId) {
        expect(body, `GAPS.md section '${entry.gapsSection}' should cite owning loop ID '${entry.loopId}'`).toContain(
          entry.loopId,
        );
      }
    }
  });

  it("has no stale missing-loop ownership claims in GAPS.md or ADVANTAGES.md", () => {
    const stalePhrases = [
      "No loop for this area was found",
      "no loop owns accessibility",
      "No performance loop was found",
      "no loop for either was found",
    ];
    for (const phrase of stalePhrases) {
      expect(gapsDoc).not.toContain(phrase);
      expect(advantagesDoc).not.toContain(phrase);
    }
  });

  it("cites only existing repository files in GAPS.md", () => {
    const paths = citedRepoPaths(gapsDoc);
    expect(paths.length).toBeGreaterThan(5);
    const missing = paths.filter((rel) => !existsSync(path.join(REPO_ROOT, rel)));
    expect(missing).toEqual([]);
  });

  it("reconciles P5, S1, A1, and G2 to main", () => {
    const sections = sectionsByH2(gapsDoc);
    expect(sections.get("Parity loop (this one)")).not.toContain("pending merge");
    expect(sections.get("Agent sessions")).toContain("src/lib/mavi/providers.ts");
    expect(sections.get("Parallel agents")).toContain("e7a35cf19");
    expect(sections.get("Git client")).toContain("src-tauri/src/commands/file_history.rs");
  });

  it("ships a read-only scheduled parity-recheck workflow", () => {
    expect(existsSync(WORKFLOW_PATH)).toBe(true);
    const workflow = readFileSync(WORKFLOW_PATH, "utf8");
    expect(workflow).toContain("schedule:");
    expect(workflow).toContain("workflow_dispatch:");
    expect(workflow).toContain("node scripts/parity-matrix.mjs --stale 31");
    expect(workflow).toContain("node scripts/parity-matrix.mjs --verify-quotes");
    expect(workflow).toContain("node scripts/parity-matrix.mjs --coverage");
    expect(workflow).toContain("GITHUB_STEP_SUMMARY");
    expect(workflow).not.toContain("contents: write");
  });
});
