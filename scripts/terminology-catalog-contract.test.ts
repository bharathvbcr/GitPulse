import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Product names and plain-language feature labels reach the reader from ONE
 * typed catalog (`src/lib/ui/copy/catalog.ts`, backed by `brand.ts`).
 *
 * Mirrors `scripts/platform-vocabulary-contract.test.ts`: scans every migrated
 * surface outside comments to guarantee zero hardcoded `GitPulse`, `ODB`,
 * `PTY`, `Lappi`, or `SQLite` strings in user-visible code or templates, and
 * verifies each audited module imports from the catalog.
 */
const ROOT = fileURLToPath(new URL("..", import.meta.url));

const AUDITED_FILES = [
  "src/lib/tools/confirmUninstall.ts",
  "src/lib/mavi/handoff.ts",
  "src/lib/workbench/sendToAgent.ts",
  "src/lib/health/agentPrompts.ts",
  "src/lib/components/ConflictEditor.svelte",
  "src/lib/components/LappiSettings.svelte",
  "src/lib/components/settings/CustomLaunchersEditor.svelte",
  "src/lib/components/onboarding/SetupWizard.svelte",
  "src/lib/components/ReflogViewer.svelte",
  "src/App.svelte",
  "src/lib/components/TerminalPanel.svelte",
  "src/lib/components/ManviStewardSettings.svelte",
] as const;

/**
 * Legacy product name and internal engineering jargon forbidden in user-facing
 * strings across all audited modules.
 */
const FORBIDDEN_TERMINOLOGY = /\b(?:GitPulse|Pure-ODB|ODB|PTY|Lappi|LAPPI_COLLECT|SQLite)\b|refs\/gitpulse\/(?:ops|proposals)/;

/**
 * Backend Git ref prefix checks (e.g. `sample.refname.startsWith("refs/gitpulse/proposals/")`)
 * are wire/protocol predicates, not user-visible strings.
 */
const BACKEND_REF_PREDICATE = /\.startsWith\(\s*["']refs\/gitpulse\/[^"']*["']\s*\)/g;

/**
 * Internal `data-testid` attributes (e.g. `data-testid="odb-proposal-panel"`)
 * are test hooks, not user-visible copy.
 */
const DATA_TESTID_ATTR = /\bdata-testid="[^"]*"/g;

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

function visibleText(file: string, line: string, inTemplate: boolean): string[] {
  return file.endsWith(".svelte") && inTemplate ? [line] : stringLiterals(line);
}

function scanSource(
  file: string,
  source: string,
  pattern: RegExp,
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
    const sanitized = outside.visible
      .replace(BACKEND_REF_PREDICATE, "")
      .replace(DATA_TESTID_ATTR, "");
    for (const candidate of visibleText(file, sanitized, inTemplate)) {
      if (pattern.test(candidate)) {
        hits.push({ file, line: index + 1, text: candidate.trim().slice(0, 100) });
      }
    }
  });
  return { hits, unclosed: state };
}

function describeHits(hits: readonly Hit[]): string {
  return hits.map((hit) => `${hit.file}:${hit.line}  ${hit.text}`).join("\n");
}

describe("terminology catalog contract", () => {
  it("contains zero hardcoded GitPulse, ODB, PTY, Lappi, or SQLite strings in migrated modules", () => {
    const hits = AUDITED_FILES.flatMap(
      (file) => scanSource(file, readFileSync(join(ROOT, file), "utf8"), FORBIDDEN_TERMINOLOGY).hits,
    );
    expect(
      hits,
      "migrated modules must read plain Waylode copy from src/lib/ui/copy/catalog.ts:\n" +
        describeHits(hits),
    ).toEqual([]);
  });

  it("wires every audited module to the typed catalog helper", () => {
    const missing = AUDITED_FILES.filter((file) => {
      const source = readFileSync(join(ROOT, file), "utf8");
      return !/from\s+["'][^"']*ui\/copy\/catalog["']/.test(source) || !/\b(?:t|tCatalog)\(/.test(source);
    });
    expect(missing, "audited files must import and call t() from ui/copy/catalog").toEqual([]);
  });

  it("closes every comment it opens across audited files", () => {
    const unclosed = AUDITED_FILES.filter(
      (file) => scanSource(file, readFileSync(join(ROOT, file), "utf8"), FORBIDDEN_TERMINOLOGY).unclosed !== "code",
    );
    expect(unclosed).toEqual([]);
  });

  it("would catch every forbidden legacy or jargon string it guards against", () => {
    for (const bad of [
      "Removes the GitPulse-owned devmap binary",
      "Pure-ODB conflict proposals",
      "Build resolved ODB tree",
      "Terminal PTY",
      "Ask Lappi on ambiguous commit types",
      "LAPPI_COLLECT=0 is set",
      "Symbol-level SQLite code map",
      "recorded under refs/gitpulse/ops",
    ]) {
      expect(FORBIDDEN_TERMINOLOGY.test(bad), bad).toBe(true);
    }

    for (const good of [
      "Removes the Waylode-owned devmap binary",
      "Staged conflict proposals",
      "Build resolved tree",
      "Interactive terminal",
      "Suggest commit type locally",
      "Local symbol-level code map",
    ]) {
      expect(FORBIDDEN_TERMINOLOGY.test(good), good).toBe(false);
    }
  });
});
