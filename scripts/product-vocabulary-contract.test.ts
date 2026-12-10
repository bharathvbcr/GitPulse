import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Product codenames, Git-internal jargon, and legacy brand copy reach the
 * reader from ONE module: `src/lib/ui/copy/productCopy.ts`.
 *
 * Modeled on `scripts/platform-vocabulary-contract.test.ts`:
 *   - Regulated codenames (`DevCouncil`, `DevMap`, `Lappi`, `Pure-ODB`,
 *     `waylode-ptyd`, `TF-IDF`) must not be hardcoded in components, views,
 *     palette, ui helpers, or `src/App.svelte`.
 *   - Legacy `gitpulse` copy (such as `gitpulse-ptyd`, `GitPulse` brand copy,
 *     or `.gitpulse-theme.json`) must not appear in user-facing text outside
 *     `src/lib/ui/copy/productCopy.ts`.
 */
const ROOT = fileURLToPath(new URL("..", import.meta.url));
const SCANNED_DIRS = [
  "src/lib/components",
  "src/lib/views",
  "src/lib/palette",
  "src/lib/ui",
];
/** Files outside those trees that still render to the reader. */
const SCANNED_FILES = ["src/App.svelte"];

/** The one module allowed to spell regulated product terms, plus its test and glossary. */
const OWNERS = new Set([
  "src/lib/ui/copy/productCopy.ts",
  "src/lib/ui/copy/productCopy.test.ts",
  "src/lib/ui/copy/vocabulary.ts",
]);

/**
 * Regulated codenames and internal systems terms that must flow through
 * `productCopy(mode)` so plain-language and technical modes stay consistent.
 */
const REGULATED_CODENAMES = /\b(DevCouncil|DevMap|Lappi|Pure-ODB|waylode-ptyd|TF-IDF)\b/;

/**
 * Legacy `gitpulse` copy that must not leak into user-facing UI strings.
 * Internal non-user-facing identifiers (CustomEvent names `gitpulse:...`,
 * DOM ids `gitpulse-...`, localStorage keys `gitpulse....`, console prefixes
 * `[gitpulse...]`, Tauri event channels, and backend filesystem paths such as
 * `.gitpulse/hooks`) are deliberately excluded so the contract catches real
 * copy regressions without forcing risky internal protocol renames.
 */
const LEGACY_BRAND_PATTERN =
  /\bGitPulse\b|\bgitpulse-ptyd\b|\.gitpulse-theme\.json|refs\/gitpulse\/(?:proposals|ops)/;

/**
 * Internal non-user-facing protocol/code contexts where `refs/gitpulse/` or
 * `GitPulse` appears in logic rather than user-facing prose (e.g., git ref
 * prefix checks, schema type names, or CSS/DOM attribute values).
 */
const INTERNAL_PROTOCOL_LINE =
  /\b(?:startsWith|includes|indexOf|match|test|replace)\(\s*["'`]refs\/gitpulse\/|import\s+type\s+\{[^}]*GitPulse|:\s*GitPulse[A-Za-z]*\b|export\s+(?:type|interface)\s+GitPulse/;

function walk(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    const path = `${dir}/${entry.name}`;
    if (entry.isDirectory()) walk(path, out);
    else if (/\.(svelte|ts)$/.test(entry.name) && !/\.(test|spec)\.ts$/.test(entry.name)) {
      out.push(path);
    }
  }
  return out;
}

/** Double-quoted, single-quoted and template string bodies on one line. */
function stringLiterals(line: string): string[] {
  return [...line.matchAll(/"([^"\\]*(?:\\.[^"\\]*)*)"|'([^'\\]*(?:\\.[^'\\]*)*)'|`([^`\\]*)`/g)]
    .map((match) => match[1] ?? match[2] ?? match[3] ?? "")
    .filter((text) => text.length > 0);
}

type CommentState = "code" | "block" | "html";
const COMMENT_CLOSERS = { block: "*/", html: "-->" } as const;

function outsideComments(line: string, state: CommentState): { visible: string; next: CommentState } {
  if (state === "code" && line.trim().startsWith("//")) return { visible: "", next: "code" };
  let visible = "";
  let rest = line;
  let current = state;
  for (;;) {
    if (current === "code") {
      const block = rest.indexOf("/*");
      const html = rest.indexOf("<!--");
      if (block < 0 && html < 0) return { visible: visible + rest, next: "code" };
      const opensBlock = html < 0 || (block >= 0 && block < html);
      const at = opensBlock ? block : html;
      visible += rest.slice(0, at);
      rest = rest.slice(at + (opensBlock ? "/*".length : "<!--".length));
      current = opensBlock ? "block" : "html";
    } else {
      const closer = COMMENT_CLOSERS[current];
      const at = rest.indexOf(closer);
      if (at < 0) return { visible, next: current };
      rest = rest.slice(at + closer.length);
      current = "code";
    }
  }
}

interface Hit {
  file: string;
  line: number;
  text: string;
}

function scannedFiles(): string[] {
  return [...SCANNED_DIRS.flatMap((dir) => walk(dir)), ...SCANNED_FILES];
}

function visibleText(file: string, line: string, inTemplate: boolean): string[] {
  return file.endsWith(".svelte") && inTemplate ? [line] : stringLiterals(line);
}

function scanSource(
  file: string,
  source: string,
  pattern: RegExp,
  ignoreLine?: RegExp,
): { hits: Hit[]; unclosed: CommentState } {
  const hits: Hit[] = [];
  let inTemplate = !file.endsWith(".svelte");
  let state: CommentState = "code";
  source.split("\n").forEach((line, index) => {
    const outside = outsideComments(line, state);
    state = outside.next;
    if (outside.visible.includes("</script>")) {
      inTemplate = true;
      return;
    }
    if (ignoreLine && ignoreLine.test(outside.visible)) {
      return;
    }
    for (const candidate of visibleText(file, outside.visible, inTemplate)) {
      if (pattern.test(candidate)) {
        hits.push({ file, line: index + 1, text: candidate.trim().slice(0, 90) });
      }
    }
  });
  return { hits, unclosed: state };
}

function scan(pattern: RegExp, ignoreLine?: RegExp): Hit[] {
  return scannedFiles()
    .filter((file) => !OWNERS.has(file))
    .flatMap(
      (file) =>
        scanSource(file, readFileSync(join(ROOT, file), "utf8"), pattern, ignoreLine).hits,
    );
}

function describeHits(hits: readonly Hit[]): string {
  return hits.map((hit) => `${hit.file}:${hit.line}  ${hit.text}`).join("\n");
}

describe("product vocabulary has one owner", () => {
  it("keeps regulated codenames out of anything a reader sees", () => {
    const hits = scan(REGULATED_CODENAMES);
    expect(
      hits,
      "these strings hardcode regulated codenames or internal systems terms; take them " +
        "from src/lib/ui/copy/productCopy.ts instead:\n" +
        describeHits(hits),
    ).toEqual([]);
  });

  it("keeps legacy gitpulse copy out of user-facing surfaces", () => {
    const hits = scan(LEGACY_BRAND_PATTERN, INTERNAL_PROTOCOL_LINE);
    expect(
      hits,
      "these strings expose legacy GitPulse branding or refs to the user; take them " +
        "from src/lib/ui/copy/productCopy.ts or update them to Waylode:\n" +
        describeHits(hits),
    ).toEqual([]);
  });

  it("would catch the wording it exists to prevent", () => {
    expect(REGULATED_CODENAMES.test("Install DevCouncil & Manvi")).toBe(true);
    expect(REGULATED_CODENAMES.test("No DevMap definition found")).toBe(true);
    expect(REGULATED_CODENAMES.test("Ask Lappi when commit type is ambiguous")).toBe(true);
    expect(REGULATED_CODENAMES.test("Pure-ODB conflict proposals")).toBe(true);
    expect(REGULATED_CODENAMES.test("persistent waylode-ptyd shells")).toBe(true);
    expect(REGULATED_CODENAMES.test("TF-IDF name ranking")).toBe(true);
    expect(LEGACY_BRAND_PATTERN.test("alive in gitpulse-ptyd")).toBe(true);
    expect(LEGACY_BRAND_PATTERN.test("refs/gitpulse/proposals/")).toBe(true);
    expect(LEGACY_BRAND_PATTERN.test(".gitpulse-theme.json")).toBe(true);
    // Plain-language wording must not trip the guard.
    expect(REGULATED_CODENAMES.test("Code map & analysis suite")).toBe(false);
    expect(REGULATED_CODENAMES.test("Commit type helper")).toBe(false);
    expect(REGULATED_CODENAMES.test("Saved conflict proposals")).toBe(false);
    expect(REGULATED_CODENAMES.test("Relevance name ranking")).toBe(false);
  });

  it("tracks multi-line comments cleanly across every scanned file", () => {
    const unclosed = scannedFiles()
      .map((file) => ({
        file,
        unclosed: scanSource(file, readFileSync(join(ROOT, file), "utf8"), REGULATED_CODENAMES)
          .unclosed,
      }))
      .filter((entry) => entry.unclosed !== "code");
    expect(unclosed).toEqual([]);
  });
});
