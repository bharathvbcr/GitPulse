// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it, vi } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";
import {
  computeCoverage,
  formatCoverage,
  loadMatrix,
  loadOwners,
  main,
  normalizeText,
  pageReadings,
  renderMatrix,
  renderSummary,
  staleSources,
  validateMatrix,
  validateOwners,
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
    const matrix = loadMatrix();
    expect(matrix.owners).toBeDefined();
    expect(validateOwners(matrix.owners, matrix.criteria)).toEqual([]);
    expect(validateMatrix(matrix)).toEqual([]);
    expect(await main(["--check"])).toBe(0);
  });

  it("has a complete owners.json manifest covering all 11 criteria areas", () => {
    const matrix = loadMatrix();
    const owners = loadOwners();
    expect(owners).toBeDefined();
    expect(Object.keys(owners.areas).sort()).toEqual(
      matrix.criteria.areas.map((a: { id: string }) => a.id).sort(),
    );
    expect(Object.keys(owners.areas)).toHaveLength(11);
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

  it("reads ordinary markup as it did before the scanner", () => {
    // The expected values are what the regular-expression version returned.
    const pages: [string, { raw: string; text: string }][] = [
      ["", { raw: "", text: "" }],
      ["plain words, no markup", { raw: "plain words no markup", text: "plain words no markup" }],
      ["<!DOCTYPE html><html><head><STYLE media=\"all\">p { color: red }</STYLE></head><body><p>Stage <b>lines</b>&nbsp;and hunks</p></body></html>", { raw: "p color red stage lines and hunks", text: "stage lines and hunks" }],
      ["<script type=\"module\">if (a < b) document.write(\"<p></p>\")</script><p>after</p><Script></SCRIPT>end", { raw: "if a afterend", text: "after end" }],
      ["wor<em>d</em>s joined <br/> split<br>here", { raw: "words joined splithere", text: "wor d s joined split here" }],
      ["a <!-- note --> b <!-- a > b --> c", { raw: "a b b c", text: "a b b c" }],
      ["<!-- <script>old()</script> --> kept <!-- <script> --> kept too", { raw: "old kept kept too", text: "kept kept too" }],
      ["1 < 2 and 3 > 2, x <= y, trailing <", { raw: "1 2 x y trailing", text: "1 2 x y trailing" }],
      ["<a<script>nested()</script>b <div title=\"<style>x{}</style>\">c</div>", { raw: "nested b x c", text: "c" }],
      ["&lt;b&gt; stays &amp; &quot;quoted&quot; &#39;too&#39;", { raw: "lt b gt stays quoted too", text: "lt b gt stays quoted too" }],
      ["<a href=\"https://example.com/?a=1&amp;b=2\">link</a><scripted>not a script</scripted>", { raw: "linknot a script", text: "link not a script" }],
    ];
    for (const [page, readings] of pages) expect(pageReadings(page), page).toEqual(readings);
  });

  it("drops a script however it is closed, and an unfinished opening tag", () => {
    expect(normalizeText("a<script>hidden()</script >b")).toBe("a b");
    expect(normalizeText("a<style>hidden {}</style\n\t>b")).toBe("a b");
    expect(normalizeText("a<script>hidden()</script foo>b")).toBe("a b");
    expect(normalizeText("a<script src=x")).toBe("a");
    expect(pageReadings("a < b <script src=x")).toEqual({ raw: "a b", text: "a b" });
    // `raw` keeps script bodies, so a quote copied from one is still found.
    expect(pageReadings("<script>kept()</script >").raw).toBe("kept");
  });

  it("keeps the rest of a page that only mentions a script tag", () => {
    expect(normalizeText("Add a `<script>` tag, then reload")).toBe("add a tag then reload");
  });

  it("reads a hostile page in one pass", () => {
    const started = performance.now();
    for (const piece of ["<", "<script>", "<script ", "</script ", "<!--", "<!--<script>"]) pageReadings(piece.repeat(40_000));
    pageReadings(`${"</script ".repeat(40_000)}>`);
    expect(performance.now() - started).toBeLessThan(wallClockBudget(2_000));
  }, 60_000);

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

  describe("owners manifest and coverage reporting", () => {
    function sampleOwners() {
      return {
        schema: 1,
        updated: "2026-12-29",
        areas: {
          git: { loopName: "Git client core", loopId: "gXtBhZ3eJl8", status: "assigned", gapsSection: "Git client" },
          perf: { loopName: "Performance & commit-graph engine", loopId: "YgeXk1glU_s", status: "assigned", gapsSection: "Performance" },
        } as Record<string, any>,
      };
    }

    it("validates owners.json against criteria areas and rejects drift", () => {
      const { criteria } = sample();
      expect(validateOwners(sampleOwners(), criteria)).toEqual([]);

      const missing = sampleOwners();
      delete missing.areas.perf;
      expect(validateOwners(missing, criteria).join("\n")).toContain("missing area 'perf'");

      const extra = sampleOwners();
      extra.areas.extra = { loopName: "Extra", loopId: null, status: "assigned", gapsSection: null };
      expect(validateOwners(extra, criteria).join("\n")).toContain("not listed in criteria.json");

      const badStatus = sampleOwners();
      badStatus.areas.git.status = "unknown";
      expect(validateOwners(badStatus, criteria).join("\n")).toContain("unknown status 'unknown'");

      const badDate = sampleOwners();
      badDate.updated = "2026-02-30";
      expect(validateOwners(badDate, criteria).join("\n")).toContain("updated is not a YYYY-MM-DD date");

      const emptyLoop = sampleOwners();
      emptyLoop.areas.git.loopName = "   ";
      expect(validateOwners(emptyLoop, criteria).join("\n")).toContain("needs a non-empty loopName");
    });

    it("fails --check when owners.json in root is invalid", async () => {
      const root = mkdtempSync(path.join(os.tmpdir(), "parity-owners-"));
      tempDirs.push(root);
      const dir = path.join(root, "docs", "parity");
      mkdirSync(path.join(dir, "data"), { recursive: true });
      const { criteria, products } = sample();
      writeFileSync(path.join(dir, "criteria.json"), JSON.stringify(criteria));
      for (const [id, data] of Object.entries(products)) writeFileSync(path.join(dir, "data", `${id}.json`), JSON.stringify(data));
      const badOwners = sampleOwners();
      delete badOwners.areas.perf;
      writeFileSync(path.join(dir, "owners.json"), JSON.stringify(badOwners));
      const error = vi.spyOn(console, "error").mockImplementation(() => {});
      try {
        expect(await main(["--check"], root)).toBe(1);
        expect(error).toHaveBeenCalledWith(expect.stringContaining("missing area 'perf'"));
      } finally {
        error.mockRestore();
      }
    });

    it("computes and prints total, per-area, and per-group coverage with --coverage", async () => {
      const matrix = sample();
      const cov = computeCoverage(matrix);
      expect(cov.total).toBe(4);
      expect(cov.verified).toBe(2);
      expect(cov.unverified).toBe(2);
      expect(cov.verifiedPct).toBe(50);
      expect(cov.areas.map((a: { id: string; unverified: number }) => [a.id, a.unverified])).toEqual([
        ["git", 0],
        ["perf", 2],
      ]);
      const formatted = formatCoverage(cov);
      expect(formatted).toContain("Total: 2/4 verified (50.0%), 2 unverified");
      expect(formatted).toContain("By area:");
      expect(formatted).toContain("By product group:");

      const root = mkdtempSync(path.join(os.tmpdir(), "parity-cov-"));
      tempDirs.push(root);
      const dir = path.join(root, "docs", "parity");
      mkdirSync(path.join(dir, "data"), { recursive: true });
      writeFileSync(path.join(dir, "criteria.json"), JSON.stringify(matrix.criteria));
      writeFileSync(path.join(dir, "owners.json"), JSON.stringify(sampleOwners()));
      for (const [id, data] of Object.entries(matrix.products)) writeFileSync(path.join(dir, "data", `${id}.json`), JSON.stringify(data));
      const log = vi.spyOn(console, "log").mockImplementation(() => {});
      try {
        expect(await main(["--coverage"], root)).toBe(0);
        expect(log).toHaveBeenCalledWith(expect.stringContaining("Total: 2/4 verified (50.0%), 2 unverified"));
      } finally {
        log.mockRestore();
      }
    });
  });
});
