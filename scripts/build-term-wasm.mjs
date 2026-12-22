#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Builds the terminal engine (`crates/waylode-term-wasm`) into
 * `src/lib/terminal/rust/waylode_term.wasm`, and records what it was built from.
 *
 *   bun run build:term-wasm           build
 *   bun run check:term-wasm           is the committed module built from these sources?
 *
 * The module is committed, so building the app needs no wasm toolchain; the
 * check compares a hash of the sources, so a forgotten rebuild fails.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const OUT = "src/lib/terminal/rust/waylode_term.wasm";
const STAMP = "src/lib/terminal/rust/waylode_term.wasm.json";
export const TERM_CRATES = ["waylode-term-core", "waylode-term-glyphs", "waylode-term-vt", "waylode-term-wasm"];
const TARGET = "wasm32-unknown-unknown";
/** In every webview the app runs in: SIMD since Safari 16.4 and Chrome 91, bulk memory since Safari 15 and Chrome 75. */
const RUSTFLAGS = "-C target-feature=+simd128,+bulk-memory";

/** Every file the module is compiled from. @param {string} root */
export function sourceFiles(root) {
  /** @type {string[]} */
  const files = [];
  /** @param {string} dir */
  const walk = (dir) => {
    for (const entry of readdirSync(path.join(root, dir), { withFileTypes: true })) {
      const at = `${dir}/${entry.name}`;
      if (entry.isDirectory()) walk(at);
      else if (entry.name.endsWith(".rs")) files.push(at);
    }
  };
  for (const crate of TERM_CRATES) {
    files.push(`crates/${crate}/Cargo.toml`);
    walk(`crates/${crate}/src`);
  }
  files.push("crates/waylode-term-wasm/Cargo.lock");
  return files.sort();
}

/** @param {string} root */
export function sourceHash(root) {
  const hash = createHash("sha256").update(RUSTFLAGS);
  for (const file of sourceFiles(root)) hash.update(`\0${file}\0`).update(readFileSync(path.join(root, file)));
  return hash.digest("hex");
}

/** @param {Buffer | string} bytes */
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

/** What is wrong with the committed module, or null. @param {string} root */
export function staleness(root) {
  if (!existsSync(path.join(root, OUT)) || !existsSync(path.join(root, STAMP))) return `${OUT} is not built`;
  const stamp = JSON.parse(readFileSync(path.join(root, STAMP), "utf8"));
  if (stamp.sources !== sourceHash(root)) return `${OUT} was built from other sources`;
  if (stamp.module !== sha256(readFileSync(path.join(root, OUT)))) return `${OUT} is not the module ${STAMP} describes`;
  return null;
}

function build() {
  const manifest = path.join(ROOT, "crates/waylode-term-wasm/Cargo.toml");
  const target = process.env.CARGO_TARGET_DIR ?? path.join(ROOT, ".gitpulse/scratch/target-term-wasm");
  execFileSync("cargo", ["build", "--release", "--locked", "--target", TARGET, "--manifest-path", manifest], {
    stdio: "inherit",
    env: { ...process.env, CARGO_TARGET_DIR: target, CARGO_INCREMENTAL: "0", RUSTFLAGS },
  });
  copyFileSync(path.join(target, TARGET, "release/waylode_term_wasm.wasm"), path.join(ROOT, OUT));
  const module = readFileSync(path.join(ROOT, OUT));
  writeFileSync(path.join(ROOT, STAMP), `${JSON.stringify({ sources: sourceHash(ROOT), module: sha256(module) }, null, 2)}\n`);
  console.log(`${OUT}: ${(statSync(path.join(ROOT, OUT)).size / 1024).toFixed(0)} KiB`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv.includes("--check")) {
    const problem = staleness(ROOT);
    if (problem) { console.error(`${problem}. Run \`bun run build:term-wasm\`.`); process.exit(1); }
  } else build();
}
