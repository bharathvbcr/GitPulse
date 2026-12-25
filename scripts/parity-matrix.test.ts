// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it, vi } from "vitest";
import {
  loadMatrix,
  main,
  normalizeText,
  renderMatrix,
  staleSources,
  validateMatrix,
} from "./parity-matrix.mjs";

const tempDirs: string[] = [];
afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function product(id: string, over: Record<string, unknown> = {}) {
  return {
    schema: 1,
    id,
    name: id.toUpperCase(),
    version: "1.0",
    checked: "2026-12-25",
    sources: { docs: { kind: "web", title: "Docs", url: "https://example.com/docs", checked: "2026-12-25" } } as Record<string, any>,
    cells: {
      "git.a": { status: "yes", note: "It does | this", sources: ["docs"] },
      "perf.a": { status: "unverified" },
    } as Record<string, any>,
    ...over,
  };
}

function sample() {
  return {
    criteria: {
      schema: 1,
      groups: [{ title: "Group", short: "group", products: ["waylode", "other"] }],
      areas: [
        { id: "git", title: "Git", criteria: [{ id: "git.a", label: "A", test: "t" }] },
        { id: "perf", title: "Perf", criteria: [{ id: "perf.a", label: "P", test: "t", evidence: "run" }] },
      ],
    },
    products: { waylode: product("waylode"), other: product("other") } as Record<string, any>,
  };
}

describe("parity matrix data", () => {
  it("is valid and MATRIX.md matches it", async () => {
    expect(validateMatrix(loadMatrix())).toEqual([]);
    expect(await main(["--check"])).toBe(0);
  });

  it("covers every product the parity goal names", () => {
    expect(Object.keys(loadMatrix().products).sort()).toEqual([
      "claude-code-desktop",
      "codex-app",
      "conductor",
      "cursor",
      "fork",
      "github-desktop",
      "gitkraken",
      "lazygit",
      "orca",
      "sublime-merge",
      "t3-code",
      "tower",
      "vibe-kanban",
      "warp",
      "waylode",
    ]);
  });
});

describe("validateMatrix", () => {
  const problemsAfter = (change: (m: ReturnType<typeof sample>) => void, exists = true) => {
    const matrix = sample();
    change(matrix);
    return validateMatrix(matrix, () => exists).join("\n");
  };

  it("accepts a sound matrix", () => {
    expect(problemsAfter(() => {})).toBe("");
  });

  it("refuses a claim without a source or a note", () => {
    expect(problemsAfter((m) => (m.products.other.cells["git.a"] = { status: "yes", note: "x" }))).toContain("needs a source");
    expect(problemsAfter((m) => (m.products.other.cells["git.a"] = { status: "yes", sources: ["docs"] }))).toContain("needs a note");
  });

  it("refuses a 'no' that only means not found", () => {
    const cell = { status: "no", note: "not in the docs", sources: ["docs"] };
    expect(problemsAfter((m) => (m.products.other.cells["git.a"] = cell))).toContain("is 'unverified'");
    expect(problemsAfter((m) => (m.products.other.cells["git.a"] = { ...cell, basis: "stated" }))).toBe("");
  });

  it("refuses a performance cell backed by a vendor's claim, and takes a run", () => {
    const cell = { status: "yes", note: "fast", sources: ["docs"] };
    expect(problemsAfter((m) => (m.products.other.cells["perf.a"] = cell))).toContain("reproduced run");
    const withRun = (m: ReturnType<typeof sample>) => {
      m.products.other.sources.run = { kind: "run", title: "Run", path: "docs/parity/runs/a.json", checked: "2026-12-25" };
      m.products.other.cells["perf.a"] = { ...cell, sources: ["run"] };
    };
    expect(problemsAfter(withRun)).toBe("");
    expect(problemsAfter(withRun, false)).toContain("missing file");
  });

  it("lets only Waylode cite this repository, inside its root", () => {
    const repo = (p: string) => ({ kind: "repo", title: "Code", path: p, checked: "2026-12-25" });
    expect(problemsAfter((m) => (m.products.waylode.sources.docs = repo("src/a.ts")))).toBe("");
    expect(problemsAfter((m) => (m.products.other.sources.docs = repo("src/a.ts")))).toContain("only Waylode");
    expect(problemsAfter((m) => (m.products.waylode.sources.docs = repo("../a.ts")))).toContain("inside this repository");
  });

  it("allows the unreleased mark only on a Waylode claim, and draws it", () => {
    const mark = (id: string) => (m: ReturnType<typeof sample>) => (m.products[id].cells["git.a"].unreleased = true);
    expect(problemsAfter(mark("waylode"))).toBe("");
    expect(problemsAfter(mark("other"))).toContain("'unreleased' may only be true");
    const matrix = sample();
    mark("waylode")(matrix);
    expect(renderMatrix(matrix)).toContain("| A | ✅† | ✅ |");
  });

  it("refuses missing, unknown and uncited entries", () => {
    expect(problemsAfter((m) => delete m.products.other.cells["git.a"])).toContain("missing");
    expect(problemsAfter((m) => (m.products.other.cells["git.b"] = { status: "unverified" }))).toContain("unknown criterion");
    expect(problemsAfter((m) => (m.products.other.cells["git.a"].sources = ["nope"]))).toContain("unknown source");
    expect(problemsAfter((m) => (m.products.other.cells["git.a"] = { status: "unverified" }))).toContain("never cited");
    expect(problemsAfter((m) => (m.products.third = product("third")))).toContain("not listed");
  });

  it("refuses bad dates and plain http", () => {
    expect(problemsAfter((m) => (m.products.other.sources.docs.checked = "2026-02-30"))).toContain("no valid checked date");
    expect(problemsAfter((m) => (m.products.other.sources.docs.checked = "2026-12-26"))).toContain("after the file's own");
    expect(problemsAfter((m) => (m.products.other.sources.docs.url = "http://example.com"))).toContain("https url");
  });
});

describe("rendering and re-checks", () => {
  it("escapes table text and shows an unverified cell as ?", () => {
    const text = renderMatrix(sample());
    expect(text).toContain("It does \\| this");
    expect(text).toContain("| P | ? | ? |");
    expect(text).toContain("**Unverified:** P.");
  });

  it("lists only sources past the limit, oldest first", () => {
    const matrix = sample();
    matrix.products.other.sources.docs.checked = "2026-10-01";
    const at = (iso: string) => staleSources(matrix, 31, new Date(iso)).map((r) => r.product);
    expect(at("2026-12-25T12:00:00Z")).toEqual(["other"]);
    expect(at("2027-01-25T00:00:00Z")).toEqual(["other"]);
    expect(at("2027-01-26T00:00:00Z")).toEqual(["other", "waylode"]);
  });

  it("matches a quote across markup, entities and curly quotes", () => {
    const page = normalizeText("<p>You&#x27;re able to <b>stage</b>&nbsp;lines &amp; hunks</p><script>no</script>");
    expect(page).toContain(normalizeText("You’re able to stage lines & hunks"));
    expect(page).not.toContain("no");
  });

  it("fails --check when MATRIX.md is out of date", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "parity-"));
    tempDirs.push(root);
    const dir = path.join(root, "docs", "parity");
    mkdirSync(path.join(dir, "data"), { recursive: true });
    const { criteria, products } = sample();
    writeFileSync(path.join(dir, "criteria.json"), JSON.stringify(criteria));
    for (const [id, data] of Object.entries(products)) writeFileSync(path.join(dir, "data", `${id}.json`), JSON.stringify(data));
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(await main(["--check"], root)).toBe(1);
      expect(await main([], root)).toBe(0);
      expect(await main(["--check"], root)).toBe(0);
      writeFileSync(path.join(dir, "MATRIX.md"), `${readFileSync(path.join(dir, "MATRIX.md"), "utf8")}edit`);
      expect(await main(["--check"], root)).toBe(1);
      expect(await main(["--chekc"], root)).toBe(2);
    } finally {
      error.mockRestore();
    }
  });
});
