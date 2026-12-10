#!/usr/bin/env node
/**
 * Fail when the vendored DevMap schemas (store, extract, lease) disagree with
 * the installed `devmap` CLI.
 *
 * Thin wrapper around DevCouncil's compiled `dc-parity --vendor-check` binary.
 * Zero JavaScript regex parsing of Rust source files lives here.
 *
 * Exit: 0 match · 1 mismatch or unavailable CLI when required · 2 usage / error.
 */
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { resolveDcParity } from "./dc-parity-runner.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function usage() {
  return formatUsage({
    name: "check-vendor-schema",
    summary: "Pin vendored DevMap schemas (store, extract, lease) against the installed devmap CLI via dc-parity.",
    flags: [
      { flag: "--allow-missing-cli", description: "Pass when `devmap` is not installed (CI without the CLI)" },
      { flag: "--json", description: "Machine-readable output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 match · 1 mismatch · 2 usage / could not read",
  });
}

/**
 * Reads the vendored `CURRENT_SCHEMA_VERSION` via `dc-parity --vendor-check`.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {number}
 */
export function readVendoredSchema(env = process.env) {
  const located = resolveDcParity(env);
  if ("error" in located) {
    throw new Error(located.error);
  }
  const run = spawnSync(
    located.bin,
    ["--vendor-check", "--allow-missing-cli", "--json", "--waylode", REPO],
    { cwd: REPO, encoding: "utf8", env, timeout: 30_000 },
  );
  if (run.error) {
    throw new Error(`dc-parity failed: ${run.error.message}`);
  }
  const parsed = JSON.parse((run.stdout || "").trim());
  if (typeof parsed.vendored !== "number" || parsed.vendored <= 0) {
    throw new Error(parsed.error || "dc-parity returned no vendored schema number");
  }
  return parsed.vendored;
}

/** @param {string[]} argv */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  const allowMissing = argv.includes("--allow-missing-cli");
  const asJson = argv.includes("--json");
  const unknown = argv.find(
    (a) => a !== "--allow-missing-cli" && a !== "--json" && a !== "--help" && a !== "-h",
  );
  if (unknown) {
    console.error(`FAIL: unknown option ${JSON.stringify(unknown)}\n`);
    console.error(usage());
    return 2;
  }

  const located = resolveDcParity(process.env);
  if ("error" in located) {
    if (asJson) console.log(JSON.stringify({ ok: false, error: located.error }));
    else console.error(`FAIL: ${located.error}`);
    return 2;
  }

  const args = ["--vendor-check", "--waylode", REPO];
  if (allowMissing) args.push("--allow-missing-cli");
  if (asJson) args.push("--json");

  const run = spawnSync(located.bin, args, {
    cwd: REPO,
    encoding: "utf8",
    env: process.env,
    timeout: 60_000,
  });

  if (run.error) {
    const msg = `dc-parity failed: ${run.error.message}`;
    if (asJson) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(`FAIL: ${msg}`);
    return 2;
  }

  if (run.stdout) process.stdout.write(run.stdout);
  if (run.stderr) process.stderr.write(run.stderr);
  return run.status ?? 2;
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("check-vendor-schema.mjs")) {
  process.exitCode = main();
}
