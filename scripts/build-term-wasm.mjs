#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Builds the terminal engine (`crates/waylode-term/wasm`) into
 * `src/lib/terminal/rust/waylode_term.wasm`, and records what it was built from.
 *
 *   bun run build:term-wasm           build
 *   bun run check:term-wasm           is the committed module built from these sources?
 *   bun run check:term-wasm --rebuild builds it again and compares the bytes
 *
 * The module is committed, so building the app needs no wasm toolchain. The
 * check compares a hash of the sources with the one recorded at the build, so
 * a forgotten rebuild fails; it believes the record. `--rebuild` believes
 * nothing: the pinned toolchain gives the same bytes from any folder, because
 * no path of the machine that built it goes into the module. That was seen on
 * macOS, where CI runs it. Whether a Linux or Windows host gives the same bytes
 * is not known, so a difference there says nothing about the module.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const OUT = "src/lib/terminal/rust/waylode_term.wasm";
const STAMP = "src/lib/terminal/rust/waylode_term.wasm.json";
export const TERM_CRATES = ["core", "glyphs", "vt", "wasm"];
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
    files.push(`crates/waylode-term/${crate}/Cargo.toml`);
    walk(`crates/waylode-term/${crate}/src`);
  }
  files.push("crates/waylode-term/Cargo.toml", "crates/waylode-term/Cargo.lock", "rust-toolchain.toml");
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

/** The module these sources give, built in `target`. @param {string} target */
function compile(target) {
  const manifest = path.join(ROOT, "crates/waylode-term/Cargo.toml");
  const { RUSTFLAGS: _ignored, ...env } = process.env;
  execFileSync("cargo", ["build", "--release", "--locked", "--package", "waylode-term-wasm", "--target", TARGET, "--manifest-path", manifest], {
    stdio: "inherit",
    env: {
      ...env, CARGO_TARGET_DIR: target, CARGO_INCREMENTAL: "0",
      // Separated by U+001F, so a folder with a space in its name stays one flag.
      CARGO_ENCODED_RUSTFLAGS: [...RUSTFLAGS.split(" "), `--remap-path-prefix=${path.resolve(ROOT)}=/waylode`].join("\x1f"),
    },
  });
  return readFileSync(path.join(target, TARGET, "release/waylode_term_wasm.wasm"));
}

const targetDir = () => path.resolve(process.env.CARGO_TARGET_DIR ?? path.join(ROOT, ".gitpulse/scratch/target-term-wasm"));

function build() {
  const module = compile(targetDir());
  writeFileSync(path.join(ROOT, OUT), module);
  writeFileSync(path.join(ROOT, STAMP), `${JSON.stringify({ sources: sourceHash(ROOT), module: sha256(module) }, null, 2)}\n`);
  console.log(`${OUT}: ${(module.length / 1024).toFixed(0)} KiB`);
}

/** Exits 1 unless the sources give the committed module, byte for byte. */
function rebuild() {
  // Its own folder under the target, emptied first: an earlier build's output must not answer for this one.
  const target = path.join(targetDir(), "rebuild");
  rmSync(target, { recursive: true, force: true });
  try {
    const [made, committed] = [compile(target), readFileSync(path.join(ROOT, OUT))];
    if (made.equals(committed)) { console.log(`${OUT} is what these sources build: sha256 ${sha256(committed)}`); return; }
    console.error(`${OUT} is not what these sources build here: ${committed.length} bytes, sha256 ${sha256(committed)}; built ${made.length} bytes, sha256 ${sha256(made)}.`);
    process.exitCode = 1;
  } finally {
    rmSync(target, { recursive: true, force: true });
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv.includes("--check")) {
    const problem = staleness(ROOT);
    if (problem) { console.error(`${problem}. Run \`bun run build:term-wasm\`.`); process.exit(1); }
    if (process.argv.includes("--rebuild")) rebuild();
  } else build();
}
