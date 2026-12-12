import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Live agent-facing error messages, resources, and prompts must name canonical
 * `waylode_*` MCP tools, not deprecated `gitpulse_*` aliases.
 *
 * By default `tools/list` hides `gitpulse_*` aliases (`src-tauri/src/mcp/mod.rs`),
 * so any production string literal naming `gitpulse_<tool>` instructs an AI
 * agent to call a tool that is not advertised. Legacy alias dispatch remains
 * supported via `TOOL_ALIAS_PREFIX` ("gitpulse_") and `canonical_tool_name`,
 * and is exercised by test files (`tool_alias_tests.rs`, `waylode-mcp.rs`
 * tests) which are intentionally skipped here.
 *
 * Non-tool persistent keys that begin with `gitpulse_` (such as the stored
 * ledger truncation marker `gitpulse_truncated` and persisted `localStorage`
 * keys) are explicitly allowlisted per file so new `gitpulse_*` tool literals
 * fail immediately.
 */

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));

const SKIP_DIRS = new Set(["node_modules", "dist", ".git", "coverage", "target", "__tests__"]);
const LEGACY_LITERAL = /\bgitpulse_[a-z][a-z0-9_]*\b/g;
const RUST_CHAR_LITERAL = /'(?:\\u\{[0-9a-fA-F_]+\}|\\x[0-9a-fA-F]{2}|\\.|[^\\'\n])'/y;
const RUST_RAW_STRING_OPEN = /[bc]?r(#*)"/y;
const RUST_STRUCT_SCAN = /\/[/*]|(?<![A-Za-z0-9_])[bc]?r#*"|"|'|[{}()[\];]/g;
const RUST_STRIP_SCAN = /\/[/*]|(?<![A-Za-z0-9_])[bc]?r#*"|"|'|#\[cfg\((?:all\()?test\b[^\n]*\]/g;
const RUST_TOKEN_SCAN = /\/[/*]|(?<![A-Za-z0-9_])[bc]?r#*"|"|'/g;

/**
 * Explicit allowlist of non-tool `gitpulse_<name>` string literals that must
 * stay stable for persisted data schemas or browser storage compatibility.
 */
const ALLOWLIST: Readonly<Record<string, ReadonlySet<string>>> = {
  // Stored ledger truncation marker key (data schema, not an MCP tool name).
  "src-tauri/src/ledger/cap.rs": new Set(["gitpulse_truncated"]),
  "src-tauri/src/mcp/mod.rs": new Set(["gitpulse_truncated"]),

  // Persisted localStorage keys in the desktop frontend.
  "src/lib/desktop/windowState.ts": new Set(["gitpulse_window_state"]),
  "src/lib/diagnostics/diagnostics.ts": new Set(["gitpulse_diagnostics_v1"]),
  "src/lib/files/editorTabPersist.ts": new Set(["gitpulse_editor_tabs_v1"]),
  "src/lib/files/fileTreeColumn.ts": new Set(["gitpulse_file_tree_column"]),
  "src/lib/files/svgPreview.ts": new Set(["gitpulse_svg_preview_prefs"]),
  "src/lib/palette/model.ts": new Set(["gitpulse_palette_frecency"]),
  "src/lib/repos/persist.ts": new Set([
    "gitpulse_workspace_v1",
    "gitpulse_recent_repos",
    "gitpulse_last_repo",
  ]),
  "src/lib/sidebar/layoutStore.ts": new Set([
    "gitpulse_sidebar_layout",
    "gitpulse_sidebar_sections",
    "gitpulse_sidebar_nav",
  ]),
  "src/lib/storage/history.ts": new Set(["gitpulse_storage_history_v1"]),
  "src/lib/stores/harnessStore.ts": new Set([
    "gitpulse_ai_model",
    "gitpulse_manvi_claude_model",
  ]),
  "src/lib/stores/interfaceStore.ts": new Set([
    "gitpulse_interface_prefs",
    "gitpulse_density_mode",
  ]),
  "src/lib/stores/themeStore.ts": new Set(["gitpulse_theme_preference"]),
  "src/lib/ui/panelModeConfig.ts": new Set(["gitpulse_panel_modes"]),
};

interface Finding {
  file: string;
  line: number;
  literal: string;
}

function lineNumberAt(text: string, offset: number): number {
  let line = 1;
  for (let i = 0; i < offset; i++) {
    if (text.charCodeAt(i) === 10) line++;
  }
  return line;
}

/**
 * Where the Rust comment, string literal, or char literal starting at `i` ends,
 * or `i` when none starts there. Returns negative `-end` for string literals
 * to avoid per-token object allocations.
 */
function rustTokenEnd(text: string, i: number): number {
  const c = text[i];
  if (c === "/" && text[i + 1] === "/") {
    const nl = text.indexOf("\n", i + 2);
    return nl < 0 ? text.length : nl;
  }
  if (c === "/" && text[i + 1] === "*") {
    let depth = 1;
    let j = i + 2;
    while (j < text.length - 1) {
      const nextOpen = text.indexOf("/*", j);
      const nextClose = text.indexOf("*/", j);
      if (nextClose < 0) return text.length;
      if (nextOpen >= 0 && nextOpen < nextClose) {
        depth++;
        j = nextOpen + 2;
      } else {
        j = nextClose + 2;
        if (--depth === 0) return j;
      }
    }
    return text.length;
  }
  if (c === '"') {
    for (let j = i + 1; j < text.length; j++) {
      if (text[j] === "\\") j++;
      else if (text[j] === '"') return -(j + 1);
    }
    return -text.length;
  }
  if (c === "'") {
    RUST_CHAR_LITERAL.lastIndex = i;
    const m = RUST_CHAR_LITERAL.exec(text);
    return m ? i + m[0].length : i;
  }
  RUST_RAW_STRING_OPEN.lastIndex = i;
  const open = RUST_RAW_STRING_OPEN.exec(text);
  if (open) {
    const close = text.indexOf(`"${open[1]}`, i + open[0].length);
    return -(close < 0 ? text.length : close + 1 + open[1].length);
  }
  return i;
}

function rustBlockEnd(text: string, open: number): number {
  let depth = 0;
  RUST_STRUCT_SCAN.lastIndex = open;
  for (let m = RUST_STRUCT_SCAN.exec(text); m !== null; m = RUST_STRUCT_SCAN.exec(text)) {
    const idx = m.index;
    const tok = m[0];
    if (tok === "{") {
      depth++;
    } else if (tok === "}") {
      if (--depth === 0) return idx + 1;
    } else if (tok !== "(" && tok !== ")" && tok !== "[" && tok !== "]" && tok !== ";") {
      const end = Math.abs(rustTokenEnd(text, idx));
      if (end > idx) RUST_STRUCT_SCAN.lastIndex = end;
    }
  }
  return text.length;
}

function rustItemEnd(text: string, from: number): number {
  let parens = 0;
  RUST_STRUCT_SCAN.lastIndex = from;
  for (let m = RUST_STRUCT_SCAN.exec(text); m !== null; m = RUST_STRUCT_SCAN.exec(text)) {
    const idx = m.index;
    const tok = m[0];
    if (tok === "(" || tok === "[") {
      parens++;
    } else if (tok === ")" || tok === "]") {
      parens--;
    } else if (tok === ";" && parens <= 0) {
      return idx + 1;
    } else if (tok === "{" && parens <= 0) {
      return rustBlockEnd(text, idx);
    } else if (tok !== "{" && tok !== "}" && tok !== ";") {
      const end = Math.abs(rustTokenEnd(text, idx));
      if (end > idx) RUST_STRUCT_SCAN.lastIndex = end;
    }
  }
  return text.length;
}

/**
 * Strips `#[cfg(test)]` / `#[cfg(all(test, ...))]` items from Rust source while
 * preserving line breaks so reported line numbers stay exact.
 */
function stripRustCfgTest(text: string): string {
  if (!text.includes("#[cfg(")) return text;
  const parts: string[] = [];
  let keepFrom = 0;
  RUST_STRIP_SCAN.lastIndex = 0;
  for (let m = RUST_STRIP_SCAN.exec(text); m !== null; m = RUST_STRIP_SCAN.exec(text)) {
    const idx = m.index;
    const tok = m[0];
    if (tok.startsWith("#[cfg(")) {
      const end = rustItemEnd(text, idx + tok.length);
      parts.push(text.slice(keepFrom, idx), text.slice(idx, end).replace(/[^\n]/g, ""));
      keepFrom = end;
      RUST_STRIP_SCAN.lastIndex = end;
      continue;
    }
    const end = Math.abs(rustTokenEnd(text, idx));
    if (end > idx) RUST_STRIP_SCAN.lastIndex = end;
  }
  if (parts.length === 0) return text;
  if (keepFrom < text.length) parts.push(text.slice(keepFrom));
  return parts.join("");
}

function scanRustSource(file: string, source: string): Finding[] {
  if (!source.includes("gitpulse_")) return [];
  const prod = stripRustCfgTest(source);
  if (!prod.includes("gitpulse_")) return [];
  const allowed = ALLOWLIST[file];
  const findings: Finding[] = [];

  RUST_TOKEN_SCAN.lastIndex = 0;
  for (let m = RUST_TOKEN_SCAN.exec(prod); m !== null; m = RUST_TOKEN_SCAN.exec(prod)) {
    const idx = m.index;
    const signedEnd = rustTokenEnd(prod, idx);
    const end = Math.abs(signedEnd);
    if (signedEnd < 0) {
      const chunk = prod.slice(idx, end);
      if (chunk.includes("gitpulse_")) {
        for (const match of chunk.matchAll(LEGACY_LITERAL)) {
          const literal = match[0];
          if (!allowed?.has(literal)) {
            findings.push({
              file,
              line: lineNumberAt(prod, idx + (match.index ?? 0)),
              literal,
            });
          }
        }
      }
    }
    if (end > idx) RUST_TOKEN_SCAN.lastIndex = end;
  }
  return findings;
}

/**
 * Scans TypeScript, JavaScript, and Svelte source for `gitpulse_<name>`
 * inside quoted string literals and template literals, skipping comments.
 */
function scanTsSource(file: string, source: string): Finding[] {
  if (!source.includes("gitpulse_")) return [];
  const allowed = ALLOWLIST[file];
  const findings: Finding[] = [];
  const isSvelte = file.endsWith(".svelte");

  const recordChunk = (start: number, end: number) => {
    const chunk = source.slice(start, end);
    for (const match of chunk.matchAll(LEGACY_LITERAL)) {
      const literal = match[0];
      if (!allowed?.has(literal)) {
        findings.push({
          file,
          line: lineNumberAt(source, start + (match.index ?? 0)),
          literal,
        });
      }
    }
  };

  let i = 0;
  const scanTemplate = () => {
    i++; // opening backtick
    let chunkStart = i;
    while (i < source.length) {
      const c = source[i];
      if (c === "\\") {
        i += 2;
        continue;
      }
      if (c === "`") {
        recordChunk(chunkStart, i);
        i++;
        return;
      }
      if (c === "$" && source[i + 1] === "{") {
        recordChunk(chunkStart, i);
        i += 2;
        scanCode(true);
        chunkStart = i;
        continue;
      }
      i++;
    }
    recordChunk(chunkStart, i);
  };

  const scanCode = (stopAtClosingBrace: boolean) => {
    let braceDepth = 0;
    while (i < source.length) {
      const c = source[i];
      if (isSvelte && c === "<" && source.startsWith("<!--", i)) {
        const close = source.indexOf("-->", i + 4);
        i = close < 0 ? source.length : close + 3;
        continue;
      }
      if (c === "/" && source[i + 1] === "/") {
        const nl = source.indexOf("\n", i + 2);
        i = nl < 0 ? source.length : nl + 1;
        continue;
      }
      if (c === "/" && source[i + 1] === "*") {
        const close = source.indexOf("*/", i + 2);
        i = close < 0 ? source.length : close + 2;
        continue;
      }
      if (c === '"' || c === "'") {
        const quote = c;
        const start = i + 1;
        i++;
        while (i < source.length) {
          if (source[i] === "\\") i += 2;
          else if (source[i] === quote) break;
          else i++;
        }
        recordChunk(start, i);
        if (i < source.length) i++;
        continue;
      }
      if (c === "`") {
        scanTemplate();
        continue;
      }
      if (stopAtClosingBrace) {
        if (c === "{") braceDepth++;
        else if (c === "}") {
          if (braceDepth === 0) {
            i++;
            return;
          }
          braceDepth--;
        }
      }
      i++;
    }
  };

  scanCode(false);
  return findings;
}

function walkFiles(dir: string, predicate: (entry: string) => boolean): string[] {
  let entries: string[];
  try {
    entries = readdirSync(dir);
  } catch {
    return [];
  }
  const results: string[] = [];
  for (const entry of entries) {
    if (SKIP_DIRS.has(entry)) continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) {
      results.push(...walkFiles(full, predicate));
    } else if (predicate(entry)) {
      results.push(full);
    }
  }
  return results;
}

const rel = (file: string) => relative(REPO_ROOT, file).split(sep).join("/");

const RUST_FILES = walkFiles(
  join(REPO_ROOT, "src-tauri/src"),
  (name) => name.endsWith(".rs") && !/_tests?\.rs$/.test(name),
);

const TS_FILES = walkFiles(
  join(REPO_ROOT, "src"),
  (name) => /\.(ts|mts|js|mjs|svelte)$/.test(name) && !/\.(test|spec)\.[^.]+$/.test(name),
);

describe("production sources do not emit deprecated gitpulse_* MCP tool names", () => {
  it("scans a real tree of production Rust and TypeScript/Svelte files", () => {
    expect(RUST_FILES.length).toBeGreaterThan(200);
    expect(TS_FILES.length).toBeGreaterThan(100);
  });

  it("flags unallowlisted gitpulse_* tool literals in Rust and TypeScript fixtures", () => {
    const rustFixture = `
// Comment mentioning gitpulse_get_task is ignored.
/* Block comment mentioning gitpulse_add_task is ignored. */
pub const TOOL_ALIAS_PREFIX: &str = "gitpulse_";

#[cfg(test)]
mod tests {
    #[test]
    fn alias_dispatch() {
        let _ = "gitpulse_complete_task";
    }
}

#[cfg(all(test, unix))]
fn unix_test_helper() -> &'static str {
    "gitpulse_list_tasks"
}

pub fn live_error() -> &'static str {
    "Re-read it with gitpulse_get_task first."
}
`;
    expect(scanRustSource("src-tauri/src/workbench/example.rs", rustFixture)).toEqual([
      {
        file: "src-tauri/src/workbench/example.rs",
        line: 20,
        literal: "gitpulse_get_task",
      },
    ]);

    const tsFixture = `
// gitpulse_complete_task in comment
/* gitpulse_list_tasks in block comment */
const prompt = \`Call gitpulse_complete_task with \${id}\`;
`;
    expect(scanTsSource("src/lib/workbench/example.ts", tsFixture)).toEqual([
      {
        file: "src/lib/workbench/example.ts",
        line: 4,
        literal: "gitpulse_complete_task",
      },
    ]);
  });

  it("allows explicitly allowlisted non-tool schema and storage keys", () => {
    const ledgerFixture = `const KEY: &str = "gitpulse_truncated";`;
    expect(scanRustSource("src-tauri/src/ledger/cap.rs", ledgerFixture)).toEqual([]);

    const storageFixture = `const KEY = "gitpulse_theme_preference";`;
    expect(scanTsSource("src/lib/stores/themeStore.ts", storageFixture)).toEqual([]);
  });

  it("finds zero unallowlisted gitpulse_* literals in production Rust sources", () => {
    const violations = RUST_FILES.flatMap((file) =>
      scanRustSource(rel(file), readFileSync(file, "utf8")),
    );
    expect(
      violations.map((v) => `${v.file}:${v.line}: ${v.literal}`),
      "Replace deprecated gitpulse_* MCP tool names with canonical waylode_* constants from crate::mcp",
    ).toEqual([]);
  });

  it("finds zero unallowlisted gitpulse_* literals in production TypeScript/Svelte sources", () => {
    const violations = TS_FILES.flatMap((file) =>
      scanTsSource(rel(file), readFileSync(file, "utf8")),
    );
    expect(
      violations.map((v) => `${v.file}:${v.line}: ${v.literal}`),
      "Replace deprecated gitpulse_* MCP tool names with canonical waylode_* names",
    ).toEqual([]);
  });
});
