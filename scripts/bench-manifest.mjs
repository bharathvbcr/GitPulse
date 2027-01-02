#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Manifest-driven benchmark discovery from `src-tauri/Cargo.toml` and
 * `crates/waylode-term` headless benchmarks.
 *
 * Replaces hardcoded `BENCHES` lists in `.github/workflows/benches.yml` so
 * every `[[bench]]` declared in `src-tauri/Cargo.toml` and every headless
 * `crates/waylode-term` benchmark is automatically discovered, categorized
 * (`standard`, `extended`, `production` or `terminal`), and filtered by target platform
 * (`linux` omits macOS-only `adv_w4b_fork_aftermath`; `macos` runs all).
 *
 * Usage:
 *   node scripts/bench-manifest.mjs [--group all|standard|extended|production|terminal]
 *     [--platform all|linux|macos] [--json]
 */

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_MANIFEST_PATH = path.join(REPO_ROOT, "src-tauri", "Cargo.toml");

/** Extended benchmarks run in a dedicated step with special env/output paths. */
export const EXTENDED_BENCHES = new Set(["idle_trim_soak", "real_repo_commit_graph"]);

/** Production-fidelity benchmarks with active SpawnGate throttling and scratch verification. */
export const PRODUCTION_BENCHES = new Set(["fleet_coordination_production"]);

/** Benchmarks that only measure macOS-specific kernel/QoS paths. */
export const MACOS_ONLY_BENCHES = new Set(["adv_w4b_fork_aftermath"]);

/**
 * Headless `crates/waylode-term` benchmarks executed via `scripts/bench-waylode-term.mjs`
 * and gated through `scripts/bench-compare.mjs --strict-new` on Tier 1 and Tier 2.
 */
export const TERMINAL_HEADLESS_BENCHES = Object.freeze([
  {
    name: "waylode_term_frame_native",
    requiredFeatures: [],
    group: /** @type {const} */ ("terminal"),
    macosOnly: false,
    runner: /** @type {const} */ ("waylode-term"),
    source: "crates/waylode-term/core/examples/frame_bench.rs",
  },
  {
    name: "waylode_term_frame_wasm",
    requiredFeatures: [],
    group: /** @type {const} */ ("terminal"),
    macosOnly: false,
    runner: /** @type {const} */ ("waylode-term"),
    source: "crates/waylode-term/core/examples/frame_bench.mjs",
  },
  {
    name: "waylode_term_vt",
    requiredFeatures: [],
    group: /** @type {const} */ ("terminal"),
    macosOnly: false,
    runner: /** @type {const} */ ("waylode-term"),
    source: "crates/waylode-term/vt/examples/bench.rs",
  },
  {
    name: "waylode_term_wasm_size",
    requiredFeatures: [],
    group: /** @type {const} */ ("terminal"),
    macosOnly: false,
    runner: /** @type {const} */ ("waylode-term"),
    source: "scripts/build-term-wasm.mjs",
  },
]);

/**
 * Parses every `[[bench]]` block from `src-tauri/Cargo.toml`.
 * @param {string} [manifestPath]
 * @returns {{ name: string, requiredFeatures: string[], group: "standard" | "extended" | "production", macosOnly: boolean, runner: "cargo" }[]}
 */
export function parseBenchManifest(manifestPath = DEFAULT_MANIFEST_PATH) {
  const toml = readFileSync(manifestPath, "utf8");
  const lines = toml.split(/\r?\n/);
  /** @type {{ name: string, requiredFeatures: string[], group: "standard" | "extended" | "production", macosOnly: boolean, runner: "cargo" }[]} */
  const benches = [];
  /** @type {{ name?: string, requiredFeatures: string[] } | null} */
  let current = null;

  const flush = () => {
    if (current?.name) {
      const group = PRODUCTION_BENCHES.has(current.name)
        ? "production"
        : EXTENDED_BENCHES.has(current.name)
          ? "extended"
          : "standard";
      benches.push({
        name: current.name,
        requiredFeatures: current.requiredFeatures,
        group,
        macosOnly: MACOS_ONLY_BENCHES.has(current.name),
        runner: "cargo",
      });
    }
    current = null;
  };

  for (const rawLine of lines) {
    const line = rawLine.replace(/#.*$/, "").trim();
    if (!line) continue;
    if (line === "[[bench]]") {
      flush();
      current = { requiredFeatures: [] };
      continue;
    }
    if (line.startsWith("[")) {
      flush();
      continue;
    }
    if (!current) continue;
    const nameMatch = /^name\s*=\s*"([^"]+)"$/.exec(line);
    if (nameMatch) {
      current.name = nameMatch[1];
      continue;
    }
    const featMatch = /^required-features\s*=\s*\[([^\]]*)\]$/.exec(line);
    if (featMatch) {
      current.requiredFeatures = [...featMatch[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    }
  }
  flush();

  return benches.sort((a, b) => a.name.localeCompare(b.name));
}

/**
 * Discovers benchmarks filtered by group and platform.
 * @param {{ manifestPath?: string, group?: "all" | "standard" | "extended" | "production" | "terminal", platform?: "all" | "linux" | "macos" }} [opts]
 */
export function discoverBenches(opts = {}) {
  const group = opts.group ?? "all";
  const platform = opts.platform ?? "all";
  const cargoBenches = parseBenchManifest(opts.manifestPath ?? DEFAULT_MANIFEST_PATH);
  const all = [...cargoBenches, ...TERMINAL_HEADLESS_BENCHES].sort((a, b) =>
    a.name.localeCompare(b.name),
  );
  return all.filter((entry) => {
    if (group !== "all" && entry.group !== group) return false;
    if (platform === "linux" && entry.macosOnly) return false;
    return true;
  });
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const out = {
    group: /** @type {"all" | "standard" | "extended" | "production" | "terminal"} */ ("all"),
    platform: /** @type {"all" | "linux" | "macos"} */ ("all"),
    json: false,
    manifestPath: DEFAULT_MANIFEST_PATH,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--group") {
      const v = next();
      if (v !== "all" && v !== "standard" && v !== "extended" && v !== "production" && v !== "terminal") {
        throw new Error(`--group must be all, standard, extended, production, or terminal (got ${v})`);
      }
      out.group = v;
    } else if (arg === "--platform") {
      const v = next().toLowerCase();
      if (v === "linux" || v === "ubuntu-latest") out.platform = "linux";
      else if (v === "macos" || v === "darwin" || v === "macos-latest") out.platform = "macos";
      else if (v === "all") out.platform = "all";
      else throw new Error(`--platform must be all, linux, or macos (got ${v})`);
    } else if (arg === "--manifest") {
      out.manifestPath = path.resolve(next());
    } else if (arg === "--json") {
      out.json = true;
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  return out;
}

/** @param {string[]} argv */
export function main(argv) {
  const args = parseArgs(argv);
  const benches = discoverBenches(args);
  if (args.json) {
    console.log(JSON.stringify(benches, null, 2));
  } else {
    for (const entry of benches) {
      console.log(entry.name);
    }
  }
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
