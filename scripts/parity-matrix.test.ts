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
  renderSummary,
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
  it("is valid, and MATRIX.md and the Why Waylode tables match it", async () => {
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
      "vscode",
      "warp",
      "waylode",
      "zed",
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

  describe("shorter tables", () => {
    const summary = { file: "docs/WHY.md", marker: "short", group: "Group", criteria: [] as string[] };
    const cell = (status: string, more = {}) => ({ status, note: "n", sources: ["docs"], ...more });
    const rowsFor = (own: object, theirs: object, listed: string[] = []) => {
      const matrix = sample();
      matrix.products.waylode.cells["git.a"] = own;
      matrix.products.other.cells["git.a"] = theirs;
      return renderSummary(matrix, { ...summary, criteria: listed }).split("\n").slice(2);
    };

    it("always shows a row where Waylode is behind, even when it is not listed", () => {
      expect(rowsFor(cell("partial"), cell("yes"))).toEqual(["| **Git** | A | ◐ | ✅ |"]);
      expect(rowsFor(cell("no", { basis: "stated" }), cell("partial"))).toEqual(["| **Git** | A | ❌ | ◐ |"]);
      expect(rowsFor({ status: "unverified" }, cell("yes"))).toEqual(["| **Git** | A | ? | ✅ |"]);
      // On main only: a person cannot use it yet, and can use the other one.
      expect(rowsFor(cell("yes", { unreleased: true }), cell("yes"))).toEqual(["| **Git** | A | ✅† | ✅ |"]);
      expect(rowsFor(cell("yes", { unreleased: true }), cell("partial"))).toEqual(["| **Git** | A | ✅† | ◐ |"]);
    });

    it("leaves out other rows unless they are listed", () => {
      expect(rowsFor(cell("yes"), cell("yes"))).toEqual([]);
      expect(rowsFor(cell("yes"), { status: "unverified" })).toEqual([]);
      expect(rowsFor(cell("yes"), cell("yes"), ["git.a"])).toEqual(["| **Git** | A | ✅ | ✅ |"]);
    });

    it("refuses an unknown row or group", () => {
      const matrix = sample() as any;
      matrix.criteria.summaries = [{ ...summary, group: "Nope", criteria: ["git.z"] }];
      const problems = validateMatrix(matrix, () => true).join("\n");
      expect(problems).toContain("unknown group 'Nope'");
      expect(problems).toContain("unknown criterion 'git.z'");
    });

    it("rewrites only its block, fails --check on an edit, and refuses a page without the block", async () => {
      const root = mkdtempSync(path.join(os.tmpdir(), "parity-short-"));
      tempDirs.push(root);
      mkdirSync(path.join(root, "docs", "parity", "data"), { recursive: true });
      const { criteria, products } = sample();
      writeFileSync(path.join(root, "docs/parity/criteria.json"), JSON.stringify({ ...criteria, summaries: [{ ...summary, criteria: ["git.a"] }] }));
      for (const [id, data] of Object.entries(products)) writeFileSync(path.join(root, "docs/parity/data", `${id}.json`), JSON.stringify(data));
      const page = path.join(root, "docs/WHY.md");
      writeFileSync(page, "before\n<!-- BEGIN GENERATED: short -->\n<!-- END GENERATED: short -->\nafter\n");
      const error = vi.spyOn(console, "error").mockImplementation(() => {});
      try {
        expect(await main([], root)).toBe(0);
        const text = readFileSync(page, "utf8");
        expect(text).toMatch(/^before\n<!-- BEGIN[^\n]*\n\| Area \| Capability \| \[WAYLODE\]\(parity\/MATRIX\.md#waylode\)[\s\S]*END GENERATED: short -->\nafter\n$/);
        expect(await main(["--check"], root)).toBe(0);
        writeFileSync(page, text.replace("| A | ✅ |", "| A | ❌ |"));
        expect(await main(["--check"], root)).toBe(1);
        writeFileSync(page, "no block\n");
        await expect(main(["--check"], root)).rejects.toThrow("no 'short' block");
      } finally {
        error.mockRestore();
      }
    });
  });
});
