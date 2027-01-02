// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import nodePath from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { buildsOnly, parseWorkflowYaml } from "./check-workflows.mjs";
import { REQUIRED_WORKFLOW_JOBS } from "./release-state.mjs";

/**
 * All three OS Rust legs (Linux, Windows, macOS) run as nextest shards
 * (`--partition hash:M/N`), and each OS's shard count is spelled in five places
 * that nothing compiles against each other: the matrix, the partition
 * denominator, the job name, the completeness check's report list and its
 * `--shards`. A matrix of two with a denominator of three leaves a third of the
 * suite unrun while every job is green, which is the failure
 * `scripts/check-shard-coverage.mjs` exists to catch at run time; this catches
 * the edit that causes it before a push.
 *
 * Each rule is a function over the workflow text, so the self-test can show the
 * rule failing on the shape it is for.
 */
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

/** The text of one top-level job. */
function jobText(ci: string, id: string): string {
  return new RegExp(`\\n  ${id}:\\n([\\s\\S]*?)(?=\\n  [a-z][a-z-]*:\\n|$)`).exec(ci)?.[1] ?? "";
}

const SHARDED_OSES = [
  { key: "linux", label: "Linux" },
  { key: "windows", label: "Windows" },
  { key: "macos", label: "macOS" },
] as const;

const BUILD_SCRIPT = "bash scripts/ci-linux-rust-build.sh";

/** A node of the workflow reader, as far as this rule walks it. */
type Node = { kind: string; value?: string } | Map<string, unknown> | unknown[] | undefined;
const field = (node: unknown, key: string): Node => (node instanceof Map ? (node.get(key) as Node) : undefined);
const text = (node: Node): string => (node && !Array.isArray(node) && !(node instanceof Map) ? (node.value ?? "") : "");
/** A folder as a workflow spells it, when it is src-tauri itself. */
const SRC_TAURI = /^(\.\/|\$\{\{ github\.workspace \}\}\/|\$GITHUB_WORKSPACE\/)?src-tauri\/?$/;
const workingDirectory = (node: unknown): string => text(field(node, "working-directory"));

/**
 * A step's commands, one at a time, each with whether it runs from src-tauri:
 * by `working-directory`, or after a `cd` there on its line or an earlier one.
 * A `cd` inside a parenthesis ends with its line. Leaving again is not followed,
 * so the rule can only ask for more than a step needs.
 */
function stepCommands(script: string, startsThere: boolean): { command: string; inSrcTauri: boolean }[] {
  const commands: { command: string; inSrcTauri: boolean }[] = [];
  let there = startsThere;
  for (const line of script.replace(/\\\n\s*/g, " ").split("\n")) {
    const code = line.replace(/(^|\s)#.*$/, "");
    let onLine = there;
    for (const command of code.split(/&&|\|\||;|\|/)) {
      const to = /(?:^|\(|\bthen\s|\bdo\s)\s*(?:cd|pushd)\s+["']?([^"'\s)]+)/.exec(command)?.[1];
      if (to && SRC_TAURI.test(to)) {
        onLine = true;
        if (!code.trim().startsWith("(")) there = true;
      }
      commands.push({ command, inSrcTauri: onLine });
    }
  }
  return commands;
}

const envOf = (node: unknown): Map<string, string> => {
  const env = field(node, "env");
  return new Map(env instanceof Map ? [...env].map(([key, value]) => [key, text(value as Node)]) : []);
};

/**
 * Which of src-tauri's test builds a command makes: the library's unit tests
 * alone ("lib"), more test programs than that ("suite"), or neither. A build of
 * one named test, example, binary or bench, and a doctest run, are neither: none
 * of them compiles the library's test harness beside the library.
 * `inSrcTauri` says the command runs from that folder, where cargo needs no
 * `--manifest-path` to mean that package.
 */
function testBuild(command: string, inSrcTauri: boolean): "lib" | "suite" | null {
  const cargo = /\bcargo (?:\+\S+ )?(test|nextest (?:run|list|archive)|llvm-cov)\b(.*)$/.exec(command);
  if (!cargo) return null;
  const manifest = /--manifest-path[ =](\S+)/.exec(cargo[2])?.[1];
  if (manifest ? !/^(\.\/)?src-tauri\/Cargo\.toml$/.test(manifest) && !(inSrcTauri && manifest === "Cargo.toml") : !inSrcTauri) return null;
  if (cargo[1] === "llvm-cov" && /^\s+(clean|report|show-env)\b/.test(cargo[2])) return null;
  const args = cargo[2].split(" -- ")[0];
  if (/--archive-file\b/.test(args) && cargo[1] === "nextest run") return null;
  if (/--(doc|test|example|bin|bench)\b/.test(args)) return null;
  return /--lib\b/.test(args) ? "lib" : "suite";
}

/**
 * A Linux runner comes with too little memory for the library's test build, and
 * much too little for it beside the library. So a Linux job that makes that
 * build goes through scripts/ci-linux-rust-build.sh first (it adds swap), and a
 * job that builds more of the suite builds the unit tests on their own before,
 * in the same environment, so that the later step does not build them again.
 */
export function linuxBuildProblems(workflows: Record<string, string>): string[] {
  const problems: string[] = [];
  for (const [file, yaml] of Object.entries(workflows)) {
    const root = parseWorkflowYaml(yaml);
    const jobs = field(root, "jobs");
    if (!(jobs instanceof Map)) continue;
    for (const [id, job] of jobs as Map<string, unknown>) {
      const runsOn = text(field(job, "runs-on"));
      const linux = runsOn.includes("ubuntu") || (runsOn.includes("matrix.") && /\bubuntu-/.test(jobText(yaml, id)));
      const steps = field(job, "steps");
      if (!linux || !Array.isArray(steps)) continue;
      let room = false;
      let libFirst: Map<string, string> | null = null;
      for (const step of steps) {
        const where = `${file} ${id}, step "${text(field(step, "name"))}"`;
        const condition = text(field(step, "if")).replace(/\s+/g, " ").trim();
        // A preparing step counts only when nothing can switch it off on Linux.
        const always = ["", "${{ !cancelled() }}", "${{ !cancelled() && runner.os == 'Linux' }}"].includes(condition);
        const env = envOf(step);
        const directory =
          workingDirectory(step) || workingDirectory(field(field(job, "defaults"), "run")) || workingDirectory(field(field(root, "defaults"), "run"));
        for (const { command, inSrcTauri } of stepCommands(text(field(step, "run")), SRC_TAURI.test(directory))) {
          const scripted = command.includes(BUILD_SCRIPT);
          if (scripted && always) room = true;
          const build = testBuild(command, inSrcTauri);
          if (!build) continue;
          if (!room) problems.push(`${where}: builds src-tauri's tests on Linux without ${BUILD_SCRIPT} before it`);
          if (build === "lib") {
            // One compile job holds rustc to one code generation thread.
            if (scripted && always && env.get("CARGO_BUILD_JOBS") !== "1" && !/\bCARGO_BUILD_JOBS=1\b/.test(command)) {
              problems.push(`${where}: builds the library's unit tests with more than one compile job`);
            }
            if (scripted && always) libFirst ??= env;
          } else if (!libFirst) {
            problems.push(`${where}: builds the suite before the library's unit tests were built on their own (--lib)`);
          } else if ([...env].some(([key, value]) => libFirst?.get(key) !== value)) {
            problems.push(`${where}: its env is not that of the unit test build before it, which would then be built again`);
          }
        }
      }
    }
  }
  return problems;
}

/** The rules the macOS archive follows (in `shardProblems`), for the suite the Windows extras job packs. */
function windowsArchiveProblems(build: string, shards: string): string[] {
  const problems: string[] = [];
  const order = (text: string, ...patterns: RegExp[]) => {
    const at = patterns.map((pattern) => text.search(pattern));
    return at.every((index, i) => index >= 0 && (i === 0 || index > at[i - 1]));
  };
  const upload = (name: string, file: string) => new RegExp(`name: ${name}\\n\\s+path: ${file}\\n\\s+if-no-files-found: error`);
  if (
    !order(
      build,
      upload("devmap-windows", "\\S+/devmap\\.exe"),
      /\n\s+run: cargo nextest archive --manifest-path src-tauri\/Cargo\.toml --locked --archive-file nextest-archive-windows\.tar\.zst\n/,
      upload("nextest-archive-windows", "nextest-archive-windows\\.tar\\.zst"),
      /\n\s+test -s src-tauri\/gen\/schemas\/acl-manifests\.json\b/,
      /\n\s+tar -cf tauri-gen-windows\.tar -C src-tauri gen\n/,
      upload("tauri-gen-windows", "tauri-gen-windows\\.tar"),
    )
  ) {
    problems.push("rust-test-windows-extras: does not pack and upload devmap, the suite and src-tauri/gen for the shards, in that order, failing on a missing one");
  }
  if (!/\n    needs: \[rust-test-windows-extras, plan\]\n/.test(shards)) problems.push("rust-test-windows: does not need rust-test-windows-extras, so a shard can start before the suite is built");
  if (
    !order(
      shards,
      /name: devmap-windows\n/,
      /name: nextest-archive-windows\n/,
      /name: tauri-gen-windows\n/,
      /\n\s+tar -xf tauri-gen-windows\.tar -C src-tauri\n\s+test -s src-tauri\/gen\/schemas\/acl-manifests\.json\b/,
      /\n\s+run: cargo nextest run /,
    )
  ) {
    problems.push("rust-test-windows: does not download devmap, the suite and src-tauri/gen and restore them before the tests run");
  }
  if (!/\n\s+run: cargo nextest run --archive-file nextest-archive-windows\.tar\.zst --extract-to src-tauri --extract-overwrite /.test(shards)) {
    problems.push("rust-test-windows: the nextest run does not run the archive extracted at src-tauri/target, where its compile-time binary paths point");
  }
  if (/Swatinem\/rust-cache|\bcargo (test|build|install)\b/.test(shards)) problems.push("rust-test-windows: a shard builds or restores a Rust cache, though it runs a prebuilt suite");
  const pin = (text: string) => /tool: cargo-nextest@(\d+\.\d+\.\d+)/.exec(text)?.[1];
  if (pin(build) !== pin(shards)) problems.push("rust-test-windows-extras and rust-test-windows pin different cargo-nextest versions");
  return problems;
}

/** What ci.yml says about the shards, or why it says nothing usable. */
export function shardProblems(ci: string, nextest: string): string[] {
  const problems: string[] = [];
  const complete = jobText(ci, "rust-test-complete");
  if (!complete) problems.push("ci.yml has no `rust-test-complete` job");
  if (jobText(ci, "rust-test")) problems.push("ci.yml still defines an unsharded `rust-test` job alongside the sharded OS jobs");

  const allRuns = ci.split("\n").filter((line) => /\bcargo nextest run\b/.test(line));
  if (allRuns.length !== SHARDED_OSES.length) {
    problems.push(`expected ${SHARDED_OSES.length} \`cargo nextest run\` lines in ci.yml, found ${allRuns.length}`);
  }

  for (const { key, label } of SHARDED_OSES) {
    const shardsId = `rust-test-${key}`;
    const extrasId = `rust-test-${key}-extras`;
    const shards = jobText(ci, shardsId);
    const extras = jobText(ci, extrasId);
    if (!shards) problems.push(`ci.yml has no \`${shardsId}\` job`);
    if (!extras) problems.push(`ci.yml has no \`${extrasId}\` job`);

    const runs = shards.split("\n").filter((line) => /\bcargo nextest run\b/.test(line));
    if (runs.length !== 1) problems.push(`${shardsId}: expected exactly one \`cargo nextest run\` line, found ${runs.length}`);
    const run = runs[0] ?? "";
    const denominator = /--partition (?:hash|slice):\$\{\{ matrix\.shard \}\}\/(\d+)/.exec(run)?.[1];
    if (!denominator) problems.push(`${shardsId}: the nextest run is not \`--partition hash|slice:\${{ matrix.shard }}/N\`, so one job would run the whole suite`);
    if (!/--profile ci\b/.test(run)) problems.push(`${shardsId}: the nextest run does not use \`--profile ci\`, which is what keeps a shard serial`);
    if (!run.includes("--no-fail-fast")) problems.push(`${shardsId}: the nextest run can stop at its first failure`);

    // The matrix axis: a plain list, so the release-gate rule can read it.
    const axis = /\n\s+shard: \[([^\]]*)\]/.exec(shards)?.[1];
    const listed = (axis ?? "").split(",").map((v) => Number(v.trim())).filter((n) => Number.isInteger(n)).sort((a, b) => a - b);
    const count = Number(denominator);
    if (axis === undefined || !denominator || listed.join(",") !== Array.from({ length: count }, (_, i) => i + 1).join(",")) {
      problems.push(`${shardsId}: the shard axis [${listed}] is not exactly 1..${denominator ?? "N"}`);
    }

    // Every other spelling of the count.
    const named = new RegExp(`name: Rust Tests \\(${label}, shard \\$\\{\\{ matrix\\.shard \\}\\}\\/(\\d+)\\)`).exec(shards)?.[1];
    if (named !== denominator) problems.push(`${shardsId}: the job name says /${named}, the partition /${denominator}`);
    const check = complete.split("\n").find((line) => line.includes("scripts/check-shard-coverage.mjs") && line.includes(`list-${key}/nextest-list.json`)) ?? "";
    if (!check) problems.push(`rust-test-complete: no step runs scripts/check-shard-coverage.mjs for ${key}`);
    const checked = /--shards (\d+)/.exec(check)?.[1];
    if (checked !== denominator) problems.push(`${shardsId}: the completeness check expects ${checked} shards, the partition has ${denominator}`);
    const reportRe = new RegExp(`junit-${key}-shard-(\\d+)\\/junit\\.xml`, "g");
    const reports = [...check.matchAll(reportRe)].map((m) => Number(m[1])).sort((a, b) => a - b);
    if (reports.join(",") !== listed.join(",")) problems.push(`${shardsId}: the completeness check reads reports [${reports}], the matrix runs shards [${listed}]`);
    const uploadRe = new RegExp(`name: junit-${key}-shard-\\$\\{\\{ matrix\\.shard \\}\\}`, "g");
    if ((shards.match(uploadRe) ?? []).length !== 1) problems.push(`${shardsId}: the shards do not each upload a \`junit-${key}-shard-<n>\` report`);

    // The completeness job waits for every job that feeds it.
    if (!new RegExp(`needs: \\[[^\\]]*\\b${shardsId}\\b[^\\]]*\\]`).test(complete) || !new RegExp(`needs: \\[[^\\]]*\\b${extrasId}\\b[^\\]]*\\]`).test(complete)) {
      problems.push(`rust-test-complete does not need both ${shardsId} and ${extrasId}`);
    }
    if (!extras.includes(`name: nextest-list-${key}`)) problems.push(`${extrasId} does not upload the suite list \`nextest-list-${key}\``);
    if (!complete.includes(`name: nextest-list-${key}`)) problems.push(`rust-test-complete does not download \`nextest-list-${key}\``);
    if (!/shell: bash\n\s+run: cargo nextest list /.test(extras)) problems.push(`${extrasId} does not write nextest-list.json through bash (UTF-8)`);

    // nextest pinned in both jobs for this OS.
    if (!/tool: cargo-nextest@\d+\.\d+\.\d+/.test(shards) || !/tool: cargo-nextest@\d+\.\d+\.\d+/.test(extras)) {
      problems.push(`cargo-nextest is not pinned to a version in both ${label} jobs`);
    }
  }

  // The completeness job never skips on its own: a skipped job reads as a pass to release-state.mjs.
  if (/^    if:/m.test(complete)) problems.push("rust-test-complete has a job-level `if`, which can skip it and leave the run green");

  // A line that only builds has no test threads to bound.
  for (const line of ci.split("\n").filter((l) => /\bcargo test --manifest-path src-tauri\/Cargo\.toml --locked/.test(l) && !buildsOnly(l))) {
    if (!line.includes("--test-threads=1")) problems.push("a `cargo test` gate line lost `--test-threads=1`");
  }

  // The macOS shards run the suite rust-build-macos built, and build nothing:
  // building it in every shard took 51-101 min on most runners, past the limit.
  const macBuild = jobText(ci, "rust-build-macos");
  const macShards = jobText(ci, "rust-test-macos");
  if (!macBuild) problems.push("ci.yml has no `rust-build-macos` job to build the macOS suite once");
  const preBuild = macBuild.search(/\n\s+run: cargo test --manifest-path src-tauri\/Cargo\.toml --locked --lib --no-run\n/);
  const archive = macBuild.search(/\n\s+run: cargo nextest archive --manifest-path src-tauri\/Cargo\.toml --locked --archive-file nextest-archive-macos\.tar\.zst\n/);
  if (archive < 0) problems.push("rust-build-macos: no step packs the suite into nextest-archive-macos.tar.zst");
  if (preBuild < 0 || (archive >= 0 && preBuild > archive)) {
    problems.push("rust-build-macos: no step builds the library's unit tests before the archive, which then builds the lib and its test harness side by side");
  }
  if (!/name: nextest-archive-macos\n\s+path: nextest-archive-macos\.tar\.zst\n\s+if-no-files-found: error/.test(macBuild)) {
    problems.push("rust-build-macos: does not upload nextest-archive-macos, failing when there is nothing to upload");
  }
  if (!/\n    needs: rust-build-macos\n/.test(macShards)) problems.push("rust-test-macos: does not need rust-build-macos, so a shard can start before the suite is built");
  if (!/name: nextest-archive-macos\n/.test(macShards)) problems.push("rust-test-macos: does not download nextest-archive-macos");
  const macRunLine = macShards.split("\n").find((line) => /\bcargo nextest run\b/.test(line)) ?? "";
  if (!/--archive-file nextest-archive-macos\.tar\.zst --extract-to src-tauri\b/.test(macRunLine)) {
    problems.push("rust-test-macos: the nextest run does not run the archive extracted at src-tauri/target, where its compile-time binary paths point");
  }
  if (/Swatinem\/rust-cache|\bcargo (test|build)\b/.test(macShards)) problems.push("rust-test-macos: a shard builds or restores a Rust cache, though it runs a prebuilt suite");
  // The build job is the one macOS job still building the whole suite; it keeps room past
  // the shards' 120 minutes in case a slow runner slows the stepwise build too.
  const buildLimit = Number(/\n    timeout-minutes: (\d+)\n/.exec(macBuild)?.[1]);
  if (!(buildLimit > 120)) problems.push(`rust-build-macos: timeout-minutes is ${buildLimit}, no more than the 120 the one-shot shard builds ran out of`);
  const macExtrasLimit = Number(/\n    timeout-minutes: (\d+)\n/.exec(jobText(ci, "rust-test-macos-extras"))?.[1]);
  if (!(macExtrasLimit > 120)) problems.push(`rust-test-macos-extras: timeout-minutes is ${macExtrasLimit}, no more than the 120 a run without a Rust cache used up`);
  // The Windows extras job builds the suite for itself and the shards, which
  // compiled it four more times before (139 min of run 53202291070).
  const winExtrasLimit = Number(/\n    timeout-minutes: (\d+)\n/.exec(jobText(ci, "rust-test-windows-extras"))?.[1]);
  if (!(winExtrasLimit > 120)) problems.push(`rust-test-windows-extras: timeout-minutes is ${winExtrasLimit}, no more than the 120 a slow runner can use up`);
  problems.push(...windowsArchiveProblems(jobText(ci, "rust-test-windows-extras"), jobText(ci, "rust-test-windows")));
  const pin = (text: string) => /tool: cargo-nextest@(\d+\.\d+\.\d+)/.exec(text)?.[1];
  if (!pin(macBuild) || pin(macBuild) !== pin(macShards)) problems.push("rust-build-macos and rust-test-macos pin different cargo-nextest versions");

  // An archive carries test binaries and OUT_DIRs, never the source tree. What
  // tauri-build writes into src-tauri/gen (the ACL manifest tests/acl_contract.rs
  // reads) is packed beside it by the build, and the build fails when the
  // manifest is not there to pack: a shard that ran without it failed four tests
  // in 0.2.0-beta.2's first run, and one that skipped them would be worse.
  const guard = macBuild.search(/\n\s+test -s src-tauri\/gen\/schemas\/acl-manifests\.json\b/);
  const pack = macBuild.search(/\n\s+tar -cf tauri-gen-macos\.tar -C src-tauri gen\n/);
  if (guard < 0) problems.push("rust-build-macos: nothing fails the build when src-tauri/gen/schemas/acl-manifests.json was not generated");
  if (pack < 0) problems.push("rust-build-macos: does not pack src-tauri/gen into tauri-gen-macos.tar for the shards");
  if (guard >= 0 && pack >= 0 && (guard > pack || (archive >= 0 && guard < archive))) {
    problems.push("rust-build-macos: the generated-manifest check must run after the archive build and before the pack");
  }
  if (!/name: tauri-gen-macos\n\s+path: tauri-gen-macos\.tar\n\s+if-no-files-found: error/.test(macBuild)) {
    problems.push("rust-build-macos: does not upload tauri-gen-macos, failing when there is nothing to upload");
  }
  const restore = macShards.search(/\n\s+tar -xf tauri-gen-macos\.tar -C src-tauri\n\s+test -s src-tauri\/gen\/schemas\/acl-manifests\.json\b/);
  const fetchGen = macShards.search(/name: tauri-gen-macos\n/);
  const runAt = macShards.search(/\n\s+run: cargo nextest run /);
  if (fetchGen < 0) problems.push("rust-test-macos: does not download tauri-gen-macos");
  if (restore < 0 || restore < fetchGen || (runAt >= 0 && restore > runAt)) {
    problems.push("rust-test-macos: does not restore src-tauri/gen from tauri-gen-macos and check the ACL manifest before the tests run");
  }

  const profile = /\n\[profile\.ci\]\n([^[]*)/.exec(nextest)?.[1] ?? "";
  if (!/^test-threads\s*=\s*1\s*$/m.test(profile)) problems.push("[profile.ci] is not `test-threads = 1`");
  if (!/^fail-fast\s*=\s*false\s*$/m.test(profile)) problems.push("[profile.ci] does not run past a failure");
  if (!/\[profile\.ci\.junit\]\s*\npath = "junit\.xml"/.test(nextest)) problems.push("[profile.ci.junit] does not write junit.xml, which the shards upload");
  return problems;
}

/**
 * Why a test in the macOS archive would fail, or compile, on a shard: a shard
 * is a fresh checkout with the archive's target/ and the packed source-tree
 * directories, and nothing else.
 *
 * - A test that starts cargo finds no fingerprints there, so a "no-op" build
 *   is a cold build of the crate: the hook test that did this ran into the
 *   600 s slow-timeout. A test that needs a binary of this crate takes it
 *   from `env!("CARGO_BIN_EXE_<name>")` in an integration test.
 * - A test that reads a path under CARGO_MANIFEST_DIR that git does not track
 *   reads something a build wrote, which a shard has only when the build packs
 *   it (`packed`, the directories of `tar -cf tauri-gen-macos.tar`).
 *
 * A tripwire for the two shapes that broke, not a proof: it sees a literal
 * `Command::new("cargo")` and a literal first path segment joined to
 * CARGO_MANIFEST_DIR. A path or a command assembled another way (through a
 * helper, a variable, a later `.push`) is not seen, so the macOS shards
 * themselves stay the check that the archive runs on its own.
 *
 * `sources` are the lib and integration-test sources of src-tauri, `tracked`
 * what `git ls-files src-tauri` lists.
 */
export function archiveRuntimeProblems(
  sources: { path: string; text: string }[],
  tracked: Set<string>,
  packed: string[],
  cargoAllowed: Record<string, string> = ARCHIVE_CARGO_ALLOWED,
): string[] {
  const problems: string[] = [];
  const allowedUsed = new Set<string>();
  const isTracked = (first: string) =>
    tracked.has(`src-tauri/${first}`) || [...tracked].some((path) => path.startsWith(`src-tauri/${first}/`));
  for (const { path, text } of sources) {
    if (/Command::new\(\s*(?:"cargo"|env!\("CARGO"\)|std::env::var(?:_os)?\("CARGO"\))/.test(text)) {
      if (path in cargoAllowed) allowedUsed.add(path);
      else problems.push(`${path}: a test starts cargo, which compiles on an archive shard; take the binary from env!("CARGO_BIN_EXE_<name>") in an integration test`);
    }
    const reads = text.matchAll(/concat!\(\s*env!\("CARGO_MANIFEST_DIR"\)\s*,\s*"\/?([^"]*)"|env!\("CARGO_MANIFEST_DIR"\)\)?\s*\.join\(\s*"([^"]*)"\)/g);
    for (const read of reads) {
      const first = (read[1] ?? read[2] ?? "").split("/")[0];
      if (first === "" || first === ".." || isTracked(first) || packed.includes(first)) continue;
      problems.push(`${path}: reads src-tauri/${first}, which git does not track and rust-build-macos does not pack for the shards`);
    }
  }
  for (const path of Object.keys(cargoAllowed)) {
    if (!allowedUsed.has(path)) problems.push(`stale ARCHIVE_CARGO_ALLOWED entry: ${path} no longer starts cargo; remove it`);
  }
  return problems;
}

/** Tests that start cargo for something other than building this crate, with why that is safe on a shard. */
const ARCHIVE_CARGO_ALLOWED: Record<string, string> = {
  "src-tauri/tests/deps_live_scan.rs":
    "runs `cargo generate-lockfile` in a temporary repository it creates, which builds nothing and reads no target directory",
};

/** Expand every non-dispatch-only job's rendered GitHub Actions display names from a workflow file. */
function expectedPushJobNames(yamlText: string): string[] {
  const root = parseWorkflowYaml(yamlText);
  if (!(root instanceof Map)) throw new Error("workflow root must be a mapping");
  const jobs = root.get("jobs");
  if (!(jobs instanceof Map)) throw new Error("workflow has no jobs mapping");
  const names: string[] = [];
  for (const [jobId, job] of jobs) {
    if (!(job instanceof Map)) continue;
    const jobIf = job.get("if");
    if (jobIf && !Array.isArray(jobIf) && !(jobIf instanceof Map) && jobIf.kind === "scalar" && jobIf.value.includes("workflow_dispatch")) {
      continue;
    }
    const nameNode = job.get("name");
    const template = nameNode && !Array.isArray(nameNode) && !(nameNode instanceof Map) && nameNode.kind === "scalar"
      ? nameNode.value
      : jobId;
    const strategy = job.get("strategy");
    const matrix = strategy instanceof Map ? strategy.get("matrix") : undefined;
    let combos: Record<string, string>[] = [{}];
    if (matrix instanceof Map) {
      for (const [axis, axisNode] of matrix) {
        let values: string[] = [];
        if (Array.isArray(axisNode)) {
          values = axisNode.flatMap((item) => (!Array.isArray(item) && !(item instanceof Map) && item.kind === "scalar" ? [item.value] : []));
        } else if (!(axisNode instanceof Map) && axisNode.kind === "flow" && axisNode.items) {
          values = axisNode.items;
        }
        if (values.length > 0) {
          combos = combos.flatMap((combo) => values.map((val) => ({ ...combo, [axis]: val })));
        }
      }
    }
    for (const combo of combos) {
      // A name that differs for a draft pull request: a push has the other one.
      const draft = /^\$\{\{ github\.event\.pull_request\.draft && '[^']*' \|\| '([^']*)' \}\}$/.exec(template);
      const rendered = (draft?.[1] ?? template).replace(/\$\{\{\s*matrix\.([A-Za-z_][\w-]*)\s*\}\}/g, (_, axis) => combo[axis] ?? "");
      names.push(rendered);
    }
  }
  return names.sort();
}

describe("ci shards contract", () => {
  const ci = read(".github/workflows/ci.yml");
  const coverage = read(".github/workflows/coverage.yml");
  const nextest = read("src-tauri/.config/nextest.toml");

  it("spells the shard count the same way everywhere across Linux, Windows, and macOS", () => {
    expect(shardProblems(ci, nextest)).toEqual([]);
  });

  it("runs nothing in the macOS archive that compiles or reads an unpacked build output on a shard", () => {
    const root = new URL("../", import.meta.url);
    const tracked = execFileSync("git", ["ls-files", "src-tauri"], { cwd: root, encoding: "utf8" }).split("\n").filter(Boolean);
    const sources = tracked
      .filter((path) => /^src-tauri\/(src|tests)\/.*\.rs$/.test(path))
      .map((path) => ({ path, text: read(path) }));
    expect(sources.length, "the scan found the src-tauri sources").toBeGreaterThan(500);
    const packed = /\n\s+tar -cf tauri-gen-macos\.tar -C src-tauri ([^\n]+)/.exec(jobText(ci, "rust-build-macos"))?.[1]?.trim().split(/\s+/) ?? [];
    expect(archiveRuntimeProblems(sources, new Set(tracked), packed)).toEqual([]);
  });

  it("never gives cargo llvm-cov --no-clean together with --no-report or --no-run", () => {
    // Either of the two implies --no-clean, and the tool stops with an error when both are given.
    const both = coverage
      .split("\n")
      .filter((line) => line.includes("cargo llvm-cov") && / --no-clean\b/.test(line) && / --no-(report|run)\b/.test(line));
    expect(both).toEqual([]);
    expect(coverage).toMatch(/cargo llvm-cov --no-report /);
  });

  it("keeps release-state.mjs REQUIRED_WORKFLOW_JOBS in exact lockstep with ci.yml and coverage.yml", () => {
    expect([...REQUIRED_WORKFLOW_JOBS["ci.yml"]].sort()).toEqual(expectedPushJobNames(ci));
    expect([...REQUIRED_WORKFLOW_JOBS["coverage.yml"]].sort()).toEqual(expectedPushJobNames(coverage));
  });

  describe("the rules fail on the shapes they are for", () => {
    const broken = (from: string | RegExp, to: string) => {
      const mutated = ci.replace(from, to);
      expect(mutated, `the mutation ${String(from)} matched nothing`).not.toBe(ci);
      return shardProblems(mutated, nextest);
    };
    const has = (problems: string[], text: string) => expect(problems).toEqual(expect.arrayContaining([expect.stringContaining(text)]));

    it("an axis shorter than the denominator", () => {
      has(broken("shard: [1, 2, 3]", "shard: [1, 2]"), "not exactly 1..3");
      has(broken("shard: [1, 2, 3, 4]", "shard: [1, 2, 3]"), "not exactly 1..4");
    });
    it("a denominator that grew without the axis", () => {
      expect(broken("hash:${{ matrix.shard }}/3", "hash:${{ matrix.shard }}/4").length).toBeGreaterThan(0);
      expect(broken("slice:${{ matrix.shard }}/4", "slice:${{ matrix.shard }}/5").length).toBeGreaterThan(0);
    });
    it("a completeness check that expects fewer shards", () => {
      has(broken("--shards 3", "--shards 2"), "expects 2 shards");
      has(broken("--shards 4", "--shards 3"), "expects 3 shards");
    });
    it("a run that is not partitioned", () => {
      has(broken(/ --partition hash:\$\{\{ matrix\.shard \}\}\/3/, ""), "whole suite");
      has(broken(/ --partition slice:\$\{\{ matrix\.shard \}\}\/4/, ""), "whole suite");
    });
    it("a completeness job that can skip itself", () => {
      has(broken("  rust-test-complete:\n    name:", "  rust-test-complete:\n    if: ${{ !cancelled() }}\n    name:"), "job-level `if`");
    });
    it("a completeness job that no longer waits for one OS's extras", () => {
      has(broken(", rust-test-windows-extras", ""), "does not need both rust-test-windows and rust-test-windows-extras");
    });
    it("a macOS build that builds the lib and its test harness together", () => {
      has(broken(/\n      - name: Build the library's unit tests first\n        run: [^\n]*\n/, "\n"), "no step builds the library's unit tests");
    });
    it("a pre-build that runs tests instead of only building", () => {
      has(broken("--locked --lib --no-run", "--locked --lib"), "lost `--test-threads=1`");
    });
    it("a macOS shard that starts before the suite is built", () => {
      has(broken("    needs: rust-build-macos\n", ""), "does not need rust-build-macos");
    });
    it("a macOS shard that builds its own suite again", () => {
      has(broken("--archive-file nextest-archive-macos.tar.zst --extract-to src-tauri --extract-overwrite ", "--manifest-path src-tauri/Cargo.toml --locked "), "does not run the archive");
    });
    it("a macOS archive extracted away from where its binary paths point", () => {
      has(broken("nextest-archive-macos.tar.zst --extract-to src-tauri ", "nextest-archive-macos.tar.zst "), "extracted at src-tauri/target");
    });
    it("a macOS build held to the limit the one-shot builds ran out of", () => {
      has(broken(/(?<=\n  rust-build-macos:\n[\s\S]*?\n    timeout-minutes: )180\n/, "120\n"), "rust-build-macos: timeout-minutes is 120, no more than the 120");
    });
    it("the macOS extras held to the limit a run without a Rust cache used up", () => {
      has(broken(/(?<=\n  rust-test-macos-extras:\n[\s\S]*?\n    timeout-minutes: )180\n/, "120\n"), "rust-test-macos-extras: timeout-minutes is 120, no more than the 120");
    });
    it("the Windows extras, which build the suite, held to a limit a slow runner can use up", () => {
      has(broken(/(?<=\n  rust-test-windows-extras:\n[\s\S]*?\n    timeout-minutes: )180\n/, "120\n"), "rust-test-windows-extras: timeout-minutes is 120, no more than the 120");
    });
    it("a Windows build that hands over less than the shards need", () => {
      for (const [from, to] of [
        ["--archive-file nextest-archive-windows.tar.zst\n", "--archive-file other.tar.zst\n"],
        ["tar -cf tauri-gen-windows.tar -C src-tauri gen\n", "true\n"],
        ["          name: devmap-windows\n          path: ~/.cache/gitpulse-ci/devmap/bin/devmap.exe\n", ""],
      ]) has(broken(from, to), "rust-test-windows-extras: does not pack and upload");
    });
    it("a Windows shard that starts early, builds, or runs without what it needs", () => {
      has(broken("    needs: [rust-test-windows-extras, plan]\n", "    needs: plan\n"), "does not need rust-test-windows-extras");
      has(broken("--archive-file nextest-archive-windows.tar.zst --extract-to src-tauri --extract-overwrite ", "--manifest-path src-tauri/Cargo.toml --locked "), "rust-test-windows: the nextest run does not run the archive");
      has(broken("tar -xf tauri-gen-windows.tar -C src-tauri\n", ""), "rust-test-windows: does not download devmap");
      has(broken("      - name: Put devmap on the path\n", "      - name: x\n        run: cargo install devmap-cli\n      - name: Put devmap on the path\n"), "rust-test-windows: a shard builds");
    });
    it("a macOS build whose archive is never uploaded", () => {
      has(broken("          name: nextest-archive-macos\n          path:", "          name: nextest-archive\n          path:"), "does not upload nextest-archive-macos");
    });
    it("a macOS build that packs no generated manifest, or packs one it never checked", () => {
      has(broken(/(?<=\n  rust-build-macos:\n[\s\S]*?)\n\s+test -s src-tauri\/gen\/schemas\/acl-manifests\.json[^\n]*/, ""), "nothing fails the build");
      has(broken("tar -cf tauri-gen-macos.tar -C src-tauri gen\n", "true\n"), "does not pack src-tauri/gen");
      has(broken("          name: tauri-gen-macos\n          path:", "          name: tauri-gen\n          path:"), "does not upload tauri-gen-macos");
    });
    it("a macOS shard that runs without the generated manifest", () => {
      has(broken("tar -xf tauri-gen-macos.tar -C src-tauri\n", ""), "does not restore src-tauri/gen");
    });
    it("a test that starts cargo, or reads a build output nobody packs", () => {
      const tracked = new Set(["src-tauri/src/lib.rs", "src-tauri/capabilities/default.json"]);
      const cargo = { path: "src-tauri/src/x.rs", text: 'let out = std::process::Command::new("cargo").args(["build"]);' };
      expect(archiveRuntimeProblems([cargo], tracked, ["gen"], {})).toEqual([expect.stringContaining("starts cargo")]);
      const gen = { path: "src-tauri/tests/y.rs", text: 'Path::new(env!("CARGO_MANIFEST_DIR")).join("gen/schemas/acl-manifests.json")' };
      expect(archiveRuntimeProblems([gen], tracked, [], {})).toEqual([expect.stringContaining("reads src-tauri/gen")]);
      expect(archiveRuntimeProblems([gen], tracked, ["gen"], {})).toEqual([]);
      const own = { path: "src-tauri/tests/z.rs", text: 'concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities/default.json")' };
      expect(archiveRuntimeProblems([own], tracked, [], {})).toEqual([]);
      expect(archiveRuntimeProblems([], tracked, [], { "src-tauri/tests/old.rs": "why" })).toEqual([expect.stringContaining("stale")]);
    });
    it("a profile that is no longer serial", () => {
      has(shardProblems(ci, nextest.replace(/(\[profile\.ci\]\ntest-threads = )1/, "$14")), "test-threads = 1");
    });
  });
});

describe("Linux builds of src-tauri's tests", () => {
  const dir = new URL("../.github/workflows/", import.meta.url);
  const workflows = Object.fromEntries(
    readdirSync(dir)
      .filter((name) => /\.ya?ml$/.test(name))
      .map((name) => [name, readFileSync(new URL(name, dir), "utf8")]),
  );

  it("make room in memory first and build the library's unit tests on their own", () => {
    expect(linuxBuildProblems(workflows)).toEqual([]);
  });

  const broken = (file: string, from: string | RegExp, to: string) => {
    const mutated = workflows[file].replace(from, to);
    expect(mutated, `the mutation ${String(from)} matched nothing`).not.toBe(workflows[file]);
    return linuxBuildProblems({ [file]: mutated });
  };
  const has = (problems: string[], part: string) => expect(problems).toEqual(expect.arrayContaining([expect.stringContaining(part)]));
  const libStep = /\n      - name: Build the library's unit tests first\n(?:        .*\n)+/;

  it("rejects a job that lost the step, on every workflow that has it", () => {
    for (const file of ["ci.yml", "release.yml", "test-parallel.yml", "manvi-compat.yml"]) {
      has(broken(file, libStep, "\n"), "before the library's unit tests");
    }
  });
  it("rejects a unit test build with more than one compile job", () => {
    const crowded = expect.arrayContaining([expect.stringContaining("unit tests with more than one compile job")]);
    for (const file of ["ci.yml", "release.yml", "test-parallel.yml", "manvi-compat.yml", "coverage.yml"]) {
      expect(broken(file, /CARGO_BUILD_JOBS(: "|=)1\b/g, "CARGO_BUILD_JOBS$14"), file).toEqual(crowded);
    }
  });
  it("rejects a new Linux job with a full test build", () => {
    const added = (run: string) =>
      linuxBuildProblems({
        "new.yml": `jobs:\n  fresh:\n    runs-on: ubuntu-latest\n    steps:\n      - name: Test\n        run: ${run}\n`,
      });
    for (const run of [
      "cargo test --manifest-path src-tauri/Cargo.toml --locked",
      "xvfb-run -a cargo nextest run --manifest-path src-tauri/Cargo.toml --locked",
      "cargo llvm-cov --branch --manifest-path src-tauri/Cargo.toml",
      "cargo test --manifest-path src-tauri/Cargo.toml --locked --no-run",
    ]) {
      has(added(run), "without bash scripts/ci-linux-rust-build.sh");
      has(added(run), "before the library's unit tests");
    }
    has(added("cargo test --manifest-path src-tauri/Cargo.toml --lib"), "without bash scripts/ci-linux-rust-build.sh");
    expect(added("cargo test --manifest-path src-tauri/Cargo.toml --locked --test gtk_runtime")).toEqual([]);
  });
  it("sees a build run from inside src-tauri, and each command of a line", () => {
    const job = (step: string, top = "") =>
      linuxBuildProblems({ "new.yml": `jobs:\n  fresh:\n    runs-on: ubuntu-latest\n${top}    steps:\n      - name: Test\n${step}\n` });
    const unprepared = "without bash scripts/ci-linux-rust-build.sh";
    has(job("        run: cd src-tauri && cargo test --locked"), unprepared);
    has(job("        run: (cd ./src-tauri && cargo nextest run)"), unprepared);
    has(job("        run: |\n          cd src-tauri\n          cargo test"), unprepared);
    has(job("        working-directory: src-tauri\n        run: cargo test"), unprepared);
    has(job("        run: cargo test", "    defaults:\n      run:\n        working-directory: src-tauri\n"), unprepared);
    has(job("        run: cd src-tauri && cargo +nightly test --manifest-path Cargo.toml"), unprepared);
    // A second command does not hide behind a narrower first one, nor behind a comment.
    has(job("        run: cargo test --manifest-path src-tauri/Cargo.toml --test one && cargo test --manifest-path src-tauri/Cargo.toml"), unprepared);
    has(job("        run: cargo test --manifest-path src-tauri/Cargo.toml # --test one"), unprepared);
    for (const other of [
      "        run: cd src-tauri/crates && cargo test",
      "        working-directory: src-tauri/crates/waylode-protocol\n        run: cargo test",
      "        run: |\n          (cd src-tauri && cargo llvm-cov clean --workspace)\n          cargo test --manifest-path crates/waylode-term/Cargo.toml",
      "        run: |\n          (cd src-tauri && true)\n          cargo test",
    ]) {
      expect(job(other), other).toEqual([]);
    }
  });
  it("rejects a unit test build in another environment than the run", () => {
    has(
      broken("release.yml", /(Build the library's unit tests first\n        shell: bash\n)        env:\n.*\n/, "$1"),
      "would then be built again",
    );
  });
  it("rejects a preparing step that a condition can switch off", () => {
    has(broken("deep-checks.yml", "if: ${{ !cancelled() }}\n        shell: bash\n        run: bash scripts/ci-linux-rust-build.sh", "if: ${{ false }}\n        shell: bash\n        run: bash scripts/ci-linux-rust-build.sh"), "without bash scripts/ci-linux-rust-build.sh");
  });
  it("rejects coverage without its swap", () => {
    has(broken("coverage.yml", /\n      - name: Make Room in Memory for the Library's Test Build\n        run: [^\n]*\n/, "\n").concat(
      broken("coverage.yml", /bash scripts\/ci-linux-rust-build\.sh (?=cargo llvm-cov[^\n]*--lib )/, ""),
    ), "before the library's unit tests");
  });
});

/**
 * The release build of the app is one very large rustc as well, and a Linux
 * runner that is lost in it leaves a release without its installers. So a Linux
 * job adds the swap before any step that makes that build.
 */
export function linuxReleaseBuilds(workflows: Record<string, string>): { builds: string[]; problems: string[] } {
  const builds: string[] = [];
  const problems: string[] = [];
  for (const [file, yaml] of Object.entries(workflows)) {
    const jobs = field(parseWorkflowYaml(yaml), "jobs");
    if (!(jobs instanceof Map)) continue;
    for (const [id, job] of jobs as Map<string, unknown>) {
      const runsOn = text(field(job, "runs-on"));
      const steps = field(job, "steps");
      if (!runsOn.includes("ubuntu") && !(runsOn.includes("matrix.") && /\bubuntu-/.test(jobText(yaml, id)))) continue;
      if (!Array.isArray(steps)) continue;
      let room = false;
      for (const step of steps) {
        const run = text(field(step, "run")).replace(/\\\n\s*/g, " ");
        if (["", "runner.os == 'Linux'"].includes(text(field(step, "if")).trim()) && run.includes(BUILD_SCRIPT)) room = true;
        const makesIt =
          text(field(step, "uses")).startsWith("tauri-apps/tauri-action@") ||
          run.split("\n").some((line) => /\b(?:bun|bunx|npx|cargo) tauri build\b/.test(line) || (/\bcargo build\b/.test(line) && /\s--release\b/.test(line) && /[ /]src-tauri\/Cargo\.toml\b/.test(line)));
        if (!makesIt) continue;
        builds.push(`${file} ${id}`);
        if (!room) problems.push(`${file} ${id}, step "${text(field(step, "name"))}": makes the release build on Linux without ${BUILD_SCRIPT} before it`);
      }
    }
  }
  return { builds, problems };
}

describe("the release build on Linux runners", () => {
  const dir = fileURLToPath(new URL("../.github/workflows/", import.meta.url));
  const workflows = Object.fromEntries(readdirSync(dir).filter((name) => name.endsWith(".yml")).map((name) => [name, readFileSync(dir + name, "utf8")]));
  it("has swap added before it in every job that makes it", () => {
    const { builds, problems } = linuxReleaseBuilds(workflows);
    expect(problems).toEqual([]);
    expect(builds).toEqual(expect.arrayContaining(["build-installers.yml build", "ci.yml arm-bundle", "release.yml headless-cli", "release.yml headless-suite"]));
  });
  it("rejects each of them without it", () => {
    for (const name of ["build-installers.yml", "ci.yml", "release.yml"]) {
      const without = workflows[name].replaceAll(/\n      - name: Make Room in Memory for the Release Build \(Linux\)\n        if: [^\n]*\n        run: [^\n]*\n/g, "\n");
      expect(without, name).not.toBe(workflows[name]);
      expect(linuxReleaseBuilds({ [name]: without }).problems.join("\n"), name).toContain("makes the release build on Linux without");
    }
  });
  it("rejects a preparing step that is switched off", () => {
    const off = workflows["build-installers.yml"].replace("if: runner.os == 'Linux'", "if: ${{ false }}");
    expect(linuxReleaseBuilds({ "build-installers.yml": off }).problems.join("\n")).toContain("makes the release build on Linux without");
  });
});

const BUILD_SCRIPT_FILE = fileURLToPath(new URL("./ci-linux-rust-build.sh", import.meta.url));
const made: string[] = [];
afterEach(() => made.splice(0).forEach((dir) => rmSync(dir, { recursive: true, force: true })));

/**
 * Runs the script with the root tools replaced by stubs that only record what
 * they were asked for: the swap file is listed once `swapon` has been asked for,
 * unless the stub is told to do nothing.
 */
function runBuild(args: string[], { freeGiB = 70, swapComesUp = true, alreadyOn = false, memoryGroups = true, limitTaken = true } = {}) {
  const dir = mkdtempSync(nodePath.join(tmpdir(), "ci-linux-build-"));
  made.push(dir);
  const on = nodePath.join(dir, "swaps");
  const calls = nodePath.join(dir, "calls");
  writeFileSync(on, "Filename Type Size Used Priority\n/mnt/swapfile file 4194300 0 -2\n" + (alreadyOn ? "/swap-ci file 10485756 0 -3\n" : ""));
  const stub = (name: string, body: string) => {
    writeFileSync(nodePath.join(dir, name), `#!/usr/bin/env bash\n${body}\n`);
    chmodSync(nodePath.join(dir, name), 0o755);
  };
  const groups = nodePath.join(dir, "cgroup");
  mkdirSync(groups);
  if (memoryGroups) writeFileSync(nodePath.join(groups, "cgroup.subtree_control"), "cpuset cpu io memory pids\n");
  // `sudo tee` really writes, into the stand-in for /sys/fs/cgroup.
  const real = `case "$1" in mkdir) exec "$@" ;; tee) ${limitTaken ? 'exec "$@"' : "exit 1"} ;; esac`;
  stub("sudo", `echo "$*" >>"${calls}"\n${real}\n${swapComesUp ? `[ "$1" = swapon ] && echo "$2 file 10485756 0 -3" >>"${on}"` : ""}\nexit 0`);
  stub("df", `echo "Filesystem 1024-blocks Used Available Capacity Mounted"; echo "/dev/root 1 1 ${freeGiB * 1024 * 1024} 1% /"`);
  stub("free", "echo stub-free");
  writeFileSync(nodePath.join(dir, "meminfo"), "MemTotal: 16384000 kB\nMemAvailable: 4096000 kB\nSwapTotal: 2048000 kB\nSwapFree: 1024000 kB\n");
  const result = spawnSync("bash", [BUILD_SCRIPT_FILE, ...args], {
    encoding: "utf8",
    env: { ...process.env, PATH: `${dir}:${process.env.PATH}`, CI_MEMINFO: nodePath.join(dir, "meminfo"), CI_SWAPS: on, CI_CGROUPS: groups },
    timeout: 30_000,
  });
  const setting = (name: string) => {
    const file = nodePath.join(groups, "waylode-build", name);
    return existsSync(file) ? readFileSync(file, "utf8").trim() : null;
  };
  return { status: result.status, out: result.stdout, err: result.stderr, limit: setting("memory.max"), member: setting("cgroup.procs"), calls: existsSync(calls) ? readFileSync(calls, "utf8") : "" };
}

describe.skipIf(process.platform === "win32")("ci-linux-rust-build.sh", () => {
  it("adds the swap, runs the build and reports the peak", () => {
    const done = runBuild(["echo", "built"]);
    expect(done.status, done.err).toBe(0);
    expect(done.calls).toContain("swapon /swap-ci");
    expect(done.out).toBe("built\n");
    expect(done.err).toContain("::notice title=Linux build memory::exit 0; peak sampled: 12000 MiB of memory in use, 1000 MiB of swap in use");
  });

  it("holds the build to all of the memory but 3 GiB, which stays with the runner", () => {
    const done = runBuild(["bash", "-c", "echo $PPID"]);
    expect(done.status, done.err).toBe(0);
    expect(done.limit).toBe("12928M");
    // The build's parent is the script itself, so the build starts inside.
    expect(done.member).toBe(done.out.trim());
    expect(done.err).not.toContain("::warning");
  });

  it.each([{ memoryGroups: false }, { limitTaken: false }])("still builds, with a warning, where no limit can be set: %o", (runner) => {
    const done = runBuild(["echo", "built"], runner);
    expect(done.status, done.err).toBe(0);
    expect(done.out).toBe("built\n");
    expect(done.err).toContain("::warning title=Linux build memory::no memory limit could be set");
  });

  it("limits nothing when it only adds the swap", () => {
    expect(runBuild([]).limit).toBeNull();
  });

  it("hands on the build's exit status, with the report", () => {
    const done = runBuild(["bash", "-c", "exit 101"]);
    expect(done.status).toBe(101);
    expect(done.err).toContain("::notice title=Linux build memory::exit 101;");
  });

  it("fails before the build when the swap does not come up", () => {
    const done = runBuild(["bash", "-c", "echo built"], { swapComesUp: false });
    expect(done.status).toBe(1);
    expect(done.out).toBe("");
    expect(done.err).toContain("::error title=Linux build memory::/swap-ci is not listed as swap after swapon");
  });

  it("fails before touching the disk when the swap file would not fit", () => {
    const done = runBuild(["bash", "-c", "echo built"], { freeGiB: 15 });
    expect(done.status).toBe(1);
    expect(done.out).toBe("");
    expect(done.calls).toBe("");
    expect(done.err).toContain("not enough disk for a 10 GiB swap file: 15 GiB free, 20 GiB needed");
  });

  it("leaves a swap file that is already on alone", () => {
    const done = runBuild([], { alreadyOn: true });
    expect(done.status, done.err).toBe(0);
    expect(done.calls).toBe("");
  });
});
