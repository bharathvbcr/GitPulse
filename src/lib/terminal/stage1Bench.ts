// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export type Stage1BenchLauncher = "codex" | "shell";

/** Explicit terminal engine pinning values supported in gated Stage 1 benchmark mode. */
export type Stage1BenchEngine = "rust-wasm" | "xterm-webgl";

/**
 * Gated Stage 1 A/B benchmark attach mode parameters.
 *
 * Active ONLY when the Tauri window URL explicitly carries
 * `?stage1BenchSession=<id>` (injected by `build_main_window_with_visibility`
 * solely when `WAYLODE_STAGE1_BENCH_SESSION` is set in the environment).
 * Inactive in all normal user launches.
 */
export interface Stage1BenchParams {
  sessionId: string;
  cols: number | null;
  rows: number | null;
  engine: Stage1BenchEngine | null;
}

function parsePositiveInt(raw: string | null): number | null {
  if (!raw) return null;
  const n = Number(raw);
  if (!Number.isInteger(n) || n <= 0) return null;
  return n;
}

function parseStage1BenchEngine(raw: string | null): Stage1BenchEngine | null {
  const trimmed = raw?.trim();
  if (trimmed === "rust-wasm" || trimmed === "xterm-webgl") return trimmed;
  return null;
}

/**
 * Parses Stage 1 benchmark attach parameters from `window.location.search`.
 * Returns `null` when not in gated benchmark mode.
 */
export function parseStage1BenchParams(search: string): Stage1BenchParams | null {
  if (!search) return null;
  const params = new URLSearchParams(search);
  const sessionId = params.get("stage1BenchSession")?.trim() ?? "";
  if (!sessionId) return null;
  return {
    sessionId,
    cols: parsePositiveInt(params.get("cols")),
    rows: parsePositiveInt(params.get("rows")),
    engine: parseStage1BenchEngine(params.get("engine")),
  };
}

/**
 * Resolves the Stage 1 benchmark launcher so `TerminalSession`'s
 * `terminalScrollbackFor` assigns 4,000 scrollback rows in default agent mode
 * (`"codex"`) and 10,000 rows when `--no-agent` is selected (`"shell"`).
 */
export function resolveStage1BenchLauncher(
  sessionId: string,
  search = "",
): Stage1BenchLauncher {
  if (search) {
    const params = new URLSearchParams(search);
    const launcher = params.get("launcher")?.trim().toLowerCase();
    if (launcher === "shell") return "shell";
    if (launcher && launcher !== "shell") return "codex";
    const noAgent = params.get("noAgent")?.trim().toLowerCase();
    if (noAgent === "1" || noAgent === "true") return "shell";
    if (noAgent === "0" || noAgent === "false") return "codex";
    const agent = params.get("agent")?.trim().toLowerCase();
    if (agent === "0" || agent === "false") return "shell";
    if (agent === "1" || agent === "true") return "codex";
  }
  return sessionId.trim().endsWith("-shell") ? "shell" : "codex";
}
