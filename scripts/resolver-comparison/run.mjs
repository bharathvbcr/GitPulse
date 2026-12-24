#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
//
// Runs the tiered conflict resolver against the mechanical one it replaced.
//
//   node scripts/resolver-comparison/run.mjs [cases per kind] [seed] [revision]
//
// The old resolver is not part of the product: it is read from Git at the last
// commit that had it. The new one is `conflict_resolver.rs` exactly as committed
// at `revision` (default: the working tree), compiled unmodified and called
// through `resolve_conflict_file`; only the modules around it are stand-ins, and
// DevMap's function positions come from the generator. See `main.rs` for the
// generator and for what is checked on every result.
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const OLD_RESOLVER_COMMIT = "6b162b8ea8";
const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..", "..");
/** @type {(...args: string[]) => string} */
const git = (...args) =>
  execFileSync("git", ["-C", root, ...args], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });

const [cases = "20000", seed = "1", revision] = process.argv.slice(2);
/** @type {(path: string) => string} */
const source = (path) =>
  revision ? git("show", `${revision}:${path}`) : readFileSync(join(root, path), "utf8");

const NEW = "src-tauri/src/engine/conflict_resolver.rs";
const oldFile = git("show", `${OLD_RESOLVER_COMMIT}:src-tauri/src/engine/land_proposals.rs`);
const start = oldFile.indexOf("pub(crate) mod mechanical_resolver {");
const end = oldFile.indexOf("\n}\n", start) + 3;
if (start < 0 || end < 3) throw new Error("The old resolver was not found in its commit");

const lock = readFileSync(join(root, "src-tauri/Cargo.lock"), "utf8");
/**
 * The newest locked version; older ones belong to other dependencies.
 * @param {string} name
 */
const pinned = (name) => {
  const versions = lock.matchAll(new RegExp(`name = "${name}"\\nversion = "([^"]+)"`, "g"));
  const version = [...versions].at(-1)?.[1];
  if (!version) throw new Error(`${name} is not in src-tauri/Cargo.lock`);
  return `=${version}`;
};

const build = join(root, ".gitpulse", "scratch", "resolver-comparison");
/** @type {(path: string, text: string) => void} */
const write = (path, text) => {
  mkdirSync(dirname(join(build, path)), { recursive: true });
  writeFileSync(join(build, path), text);
};
/** @type {(name: string, dependencies?: string[]) => void} */
const manifest = (name, dependencies = []) =>
  write(
    `${name}/Cargo.toml`,
    `[package]\nname = "${name}"\nversion = "0.0.0"\nedition = "2021"\n\n[dependencies]\n${dependencies.join("\n")}\n`,
  );
write(
  "Cargo.toml",
  '[workspace]\nresolver = "2"\nmembers = ["devmap-extract", "devmap-store", "resolver-comparison"]\n',
);
manifest("devmap-extract");
manifest("devmap-store");
manifest("resolver-comparison", [
  'devmap-extract = { path = "../devmap-extract" }',
  'devmap-store = { path = "../devmap-store" }',
  `getrandom = "${pinned("getrandom")}"`,
  `serde = { version = "${pinned("serde")}", features = ["derive"] }`,
  `serde_json = "${pinned("serde_json")}"`,
  `toml_edit = { version = "${pinned("toml_edit").split("+")[0]}", default-features = false, features = ["parse", "display"] }`,
]);
const sections = readFileSync(join(here, "stand_ins.rs"), "utf8").split(/^\/\/ --- (.+) ---\n/m);
for (let at = 1; at < sections.length; at += 2) write(sections[at], sections[at + 1]);
write("resolver-comparison/src/main.rs", readFileSync(join(here, "main.rs"), "utf8"));
write("resolver-comparison/src/engine/conflict_resolver.rs", source(NEW));
write("resolver-comparison/src/diff/conflict.rs", source("src-tauri/src/diff/conflict.rs"));
write("resolver-comparison/src/engine/mechanical_resolver.rs", oldFile.slice(start, end));

const blob = execFileSync("git", ["-C", root, "hash-object", "--stdin"], {
  encoding: "utf8",
  input: source(NEW),
}).trim();
const head = git("rev-parse", revision ?? "HEAD").trim();
const committed = git("rev-parse", `${head}:${NEW}`).trim();
console.log(`old: ${OLD_RESOLVER_COMMIT} land_proposals.rs, mod mechanical_resolver`);
console.log(`new: ${NEW} blob ${blob}`);
console.log(`     ${blob === committed ? "as committed in" : "NOT the version committed in"} ${head}`);
console.log(`${cases} cases per kind, seed ${seed}\n`);
execFileSync(
  "cargo",
  ["run", "--release", "--quiet", "--manifest-path", join(build, "Cargo.toml"), "-p", "resolver-comparison", "--", cases, seed],
  { stdio: "inherit", env: { ...process.env, CARGO_TARGET_DIR: join(build, "target") } },
);
