#!/usr/bin/env node
/**
 * Does every installed reader agree with the schemas DevCouncil writes?
 *
 * Thin wrapper around DevCouncil's compiled `dc-parity` binary, preserving
 * existing CLI flags (`--app`, `--timeout`, `--json`, `--help`, `-h`) and exit
 * codes (`0`, `1`, `2`), plus Waylode's byte-for-byte check of Manvi's serve
 * contract (`contracts/serve.ops.schema.json`).
 *
 * Zero JavaScript regex parsing of Rust source files lives here.
 *
 * Exit: 0 every present reader matches · 1 stale, unverifiable, or owner unreadable · 2 usage.
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { DEFAULT_TIMEOUT_MS } from "./check-mcp-install.mjs";
import { resolveDcParity, resolveDevCouncilRoot } from "./dc-parity-runner.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { failOnGitBound, findSibling } from "./vendor-crates.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** @typedef {"match" | "stale" | "unverifiable" | "absent"} Verdict */
/** @typedef {{ reader: string, verdict: Verdict, detail: string }} Row */

/** The contract Manvi owns and Waylode copies, relative to either checkout. */
export const SERVE_CONTRACT = path.join("contracts", "serve.ops.schema.json");

/**
 * Compares Waylode's copy of Manvi's serve contract byte for byte.
 *
 * @param {string} reader
 * @param {string} copy
 * @param {string | null} ownerCheckout
 * @returns {Row}
 */
export function contractRow(reader, copy, ownerCheckout) {
  if (ownerCheckout === null) return { reader, verdict: "absent", detail: "no owner checkout found" };
  const owned = path.join(ownerCheckout, SERVE_CONTRACT);
  if (!existsSync(owned)) return { reader, verdict: "unverifiable", detail: `${owned} is missing` };
  if (!existsSync(copy)) return { reader, verdict: "unverifiable", detail: `${copy} is missing` };
  return readFileSync(copy, "utf8") === readFileSync(owned, "utf8")
    ? { reader, verdict: "match", detail: `identical to ${owned}` }
    : { reader, verdict: "stale", detail: `differs from ${owned}; copy Manvi's file over Waylode's and update the Rust side to it` };
}

/**
 * @param {Row[]} rows
 * @returns {{ ok: boolean, summary: string }}
 */
export function summarize(rows) {
  /** @type {Record<Verdict, number>} */
  const counts = { match: 0, stale: 0, unverifiable: 0, absent: 0 };
  for (const row of rows) counts[row.verdict] += 1;
  const ok = counts.stale === 0 && counts.unverifiable === 0 && counts.match > 0;
  const parts = /** @type {Verdict[]} */ (["match", "stale", "unverifiable", "absent"])
    .filter((verdict) => counts[verdict] > 0)
    .map((verdict) => `${counts[verdict]} ${verdict === "absent" ? "absent (not checked)" : verdict}`);
  return { ok, summary: `${ok ? "OK" : "FAIL"}: ${parts.join(" · ") || "nothing checked"}` };
}

/** @param {string} name @param {string | undefined} override */
function checkout(name, override) {
  const found = override ?? findSibling(name, REPO_ROOT);
  return found && existsSync(found) ? found : null;
}

/**
 * Runs `dc-parity --json` and appends Waylode's serve-contract row.
 *
 * @param {{ app: string, timeoutMs: number, env?: NodeJS.ProcessEnv }} options
 * @returns {Promise<{ owner: Record<string, number> | null, ownerError: string | null, devcouncil: string | null, rows: Row[] }>}
 */
export async function collect({ app, timeoutMs, env = process.env }) {
  const located = resolveDcParity(env);
  if ("error" in located) {
    return { owner: null, ownerError: located.error, devcouncil: null, rows: [] };
  }

  const devcouncil = resolveDevCouncilRoot(env);
  const manvi = checkout("Manvi", env.WAYLODE_MANVI_ROOT ?? env.GITPULSE_MANVI_ROOT);
  const jarvis = checkout("Jarvis", env.WAYLODE_JARVIS_ROOT ?? env.GITPULSE_JARVIS_ROOT);

  const cliArgs = [
    "--json",
    "--waylode", REPO_ROOT,
    "--app", app,
    "--timeout", String(timeoutMs),
  ];
  if (devcouncil) cliArgs.push("--devcouncil", devcouncil);
  if (manvi) cliArgs.push("--manvi", manvi);
  if (jarvis) cliArgs.push("--jarvis", jarvis);

  const run = spawnSync(located.bin, cliArgs, {
    cwd: REPO_ROOT,
    encoding: "utf8",
    env,
    timeout: Math.max(60_000, timeoutMs * 4),
  });
  if (run.error) {
    return { owner: null, ownerError: `dc-parity failed: ${run.error.message}`, devcouncil, rows: [] };
  }
  if (run.status === 2) {
    return {
      owner: null,
      ownerError: (run.stderr || run.stdout || "dc-parity returned usage error").trim(),
      devcouncil,
      rows: [],
    };
  }

  /** @type {{ ok: boolean, owner: Record<string, number>, devcouncil: string | null, rows: Row[], summary: string }} */
  let parsed;
  try {
    parsed = JSON.parse((run.stdout || "").trim());
  } catch (err) {
    return {
      owner: null,
      ownerError: `dc-parity output is not valid JSON: ${err instanceof Error ? err.message : String(err)}`,
      devcouncil,
      rows: [],
    };
  }

  const rows = [...parsed.rows];
  rows.push(contractRow("Waylode copy of Manvi's serve contract", path.join(REPO_ROOT, SERVE_CONTRACT), manvi));

  return {
    owner: parsed.owner,
    ownerError: null,
    devcouncil: parsed.devcouncil ?? devcouncil,
    rows,
  };
}

export function usage() {
  return formatUsage({
    name: "check-schema-parity",
    summary: "Ask every installed reader which DevCouncil schemas it reads via dc-parity, and compare them with what DevCouncil writes.",
    flags: [
      { flag: "--app <path>", description: "The Waylode.app bundle to ask (default /Applications/Waylode.app)" },
      { flag: "--timeout <ms>", description: `Per-server handshake budget (default ${DEFAULT_TIMEOUT_MS})` },
      { flag: "--json", description: "Machine-readable result" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 every present reader matches · 1 stale, unverifiable, or owner unreadable · 2 usage",
  });
}

/**
 * @param {string[]} argv
 * @returns {{ app: string, timeoutMs: number, json: boolean } | { error: string }}
 */
export function parseArgs(argv) {
  let app = "/Applications/Waylode.app";
  let timeoutMs = DEFAULT_TIMEOUT_MS;
  let json = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") json = true;
    else if (arg === "--app" && argv[i + 1]) app = argv[++i];
    else if (arg === "--timeout" && argv[i + 1]) {
      timeoutMs = Number(argv[++i]);
      if (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0) return { error: "--timeout takes a positive whole number of milliseconds" };
    } else return { error: `unknown option ${JSON.stringify(arg)}` };
  }
  return { app, timeoutMs, json };
}

/** @param {string[]} argv */
export async function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  const args = parseArgs(argv);
  if ("error" in args) {
    console.error(`FAIL: ${args.error}\n`);
    console.error(usage());
    return 2;
  }
  return failOnGitBound(() => report(args));
}

/** @param {{ app: string, timeoutMs: number, json: boolean }} args */
async function report(args) {
  const result = await collect(args);
  if (result.owner === null) {
    if (args.json) console.log(JSON.stringify({ ok: false, error: result.ownerError, rows: [] }));
    else console.error(`FAIL: ${result.ownerError}`);
    return 1;
  }
  const { ok, summary } = summarize(result.rows);
  if (args.json) {
    console.log(JSON.stringify({ ok, owner: result.owner, devcouncil: result.devcouncil, rows: result.rows, summary }));
    return ok ? 0 : 1;
  }
  const o = result.owner;
  console.log(
    `DevCouncil writes devmap store ${o.store}, dc-store ${o.dc_store}, workbench ${o.workbench}, devmap-extract ${o.extract}, stack lease ${o.lease}, dc-verify ${o.dc_verify}, dc-evidence ${o.dc_evidence}, dc-grep ${o.dc_grep} (${result.devcouncil ?? "compiled-in"})\n`,
  );
  const width = Math.max(...result.rows.map((row) => row.reader.length));
  for (const row of result.rows) {
    console.log(`  ${row.reader.padEnd(width)}  ${row.verdict.padEnd(12)}  ${row.detail}`);
  }
  console.log(`\n${summary}`);
  return ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main();
}
