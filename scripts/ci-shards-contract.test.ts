import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";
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
    const denominator = /--partition hash:\$\{\{ matrix\.shard \}\}\/(\d+)/.exec(run)?.[1];
    if (!denominator) problems.push(`${shardsId}: the nextest run is not \`--partition hash:\${{ matrix.shard }}/N\`, so one job would run the whole suite`);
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

  // A `--no-run` line only builds, so it has no test threads to bound.
  for (const line of ci.split("\n").filter((l) => /\bcargo test --manifest-path src-tauri\/Cargo\.toml --locked/.test(l) && !/--no-run\b/.test(l))) {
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

/** What release.yml says about its sharded Linux tag-time tests, or why it is misconfigured. */
export function releaseShardProblems(release: string, ci: string, nextest: string): string[] {
  const problems: string[] = [];
  if (jobText(release, "tests")) problems.push("release.yml still defines an unsharded `tests` job");
  const shards = jobText(release, "tests-rust");
  const extras = jobText(release, "tests-rust-extras");
  const frontend = jobText(release, "tests-frontend");
  const complete = jobText(release, "tests-complete");
  if (!frontend) problems.push("release.yml has no `tests-frontend` job");
  if (!shards) problems.push("release.yml has no `tests-rust` job");
  if (!extras) problems.push("release.yml has no `tests-rust-extras` job");
  if (!complete) problems.push("release.yml has no `tests-complete` job");

  const runs = shards.split("\n").filter((line) => /\bcargo nextest run\b/.test(line));
  if (runs.length !== 1) problems.push(`tests-rust: expected exactly one \`cargo nextest run\` line, found ${runs.length}`);
  const run = runs[0] ?? "";
  const denominator = /--partition hash:\$\{\{ matrix\.shard \}\}\/(\d+)/.exec(run)?.[1];
  if (!denominator) problems.push("tests-rust: the nextest run is not `--partition hash:${{ matrix.shard }}/N`");
  if (!/--profile ci\b/.test(run)) problems.push("tests-rust: the nextest run does not use `--profile ci`");
  if (!run.includes("--no-fail-fast")) problems.push("tests-rust: the nextest run can stop at its first failure");

  const axis = /\n\s+shard: \[([^\]]*)\]/.exec(shards)?.[1];
  const listed = (axis ?? "").split(",").map((v) => Number(v.trim())).filter((n) => Number.isInteger(n)).sort((a, b) => a - b);
  const count = Number(denominator);
  if (axis === undefined || !denominator || listed.join(",") !== Array.from({ length: count }, (_, i) => i + 1).join(",")) {
    problems.push(`tests-rust: the shard axis [${listed}] is not exactly 1..${denominator ?? "N"}`);
  }

  const named = /name: Pre-flight Tests \(Rust, shard \$\{\{ matrix\.shard \}\}\/(\d+)\)/.exec(shards)?.[1];
  if (named !== denominator) problems.push(`tests-rust: the job name says /${named}, the partition /${denominator}`);

  const uploadRe = /name: release-junit-linux-shard-\$\{\{ matrix\.shard \}\}/g;
  if ((shards.match(uploadRe) ?? []).length !== 1) problems.push("tests-rust: shards do not upload `release-junit-linux-shard-<n>`");
  if (!extras.includes("name: release-nextest-list-linux")) problems.push("tests-rust-extras: does not upload `release-nextest-list-linux`");
  if (!/shell: bash\n\s+run: cargo nextest list /.test(extras)) problems.push("tests-rust-extras: does not write nextest-list.json through bash");

  const check = complete.split("\n").find((line) => line.includes("scripts/check-shard-coverage.mjs")) ?? "";
  if (!check) problems.push("tests-complete: no step runs scripts/check-shard-coverage.mjs");
  const checked = /--shards (\d+)/.exec(check)?.[1];
  if (checked !== denominator) problems.push(`tests-complete: expects ${checked} shards, partition has ${denominator}`);
  const reports = [...check.matchAll(/release-junit-linux-shard-(\d+)\/junit\.xml/g)].map((m) => Number(m[1])).sort((a, b) => a - b);
  if (reports.join(",") !== listed.join(",")) problems.push(`tests-complete: reads reports [${reports}], matrix runs [${listed}]`);
  if (!complete.includes("name: release-nextest-list-linux")) problems.push("tests-complete: does not download `release-nextest-list-linux`");
  for (const dep of ["preflight", "ci-provenance", "tests-frontend", "tests-rust", "tests-rust-extras"]) {
    if (!new RegExp(`needs: \\[[^\\]]*\\b${dep}\\b[^\\]]*\\]`).test(complete)) {
      problems.push(`tests-complete: does not need ${dep}`);
    }
  }
  if (/^    if:/m.test(complete)) problems.push("tests-complete has a job-level `if`, which can skip it and leave the gate green");

  const ciNextestPin = /tool: cargo-nextest@(\d+\.\d+\.\d+)/.exec(ci)?.[1];
  const shardPin = /tool: cargo-nextest@(\d+\.\d+\.\d+)/.exec(shards)?.[1];
  const extrasPin = /tool: cargo-nextest@(\d+\.\d+\.\d+)/.exec(extras)?.[1];
  if (!ciNextestPin || shardPin !== ciNextestPin || extrasPin !== ciNextestPin) {
    problems.push(`release.yml cargo-nextest pins (${shardPin}, ${extrasPin}) do not match ci.yml (${ciNextestPin})`);
  }

  const profile = /\n\[profile\.ci\]\n([^[]*)/.exec(nextest)?.[1] ?? "";
  if (!/^test-threads\s*=\s*1\s*$/m.test(profile)) problems.push("[profile.ci] is not `test-threads = 1`");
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
      const rendered = template.replace(/\$\{\{\s*matrix\.([A-Za-z_][\w-]*)\s*\}\}/g, (_, axis) => combo[axis] ?? "");
      names.push(rendered);
    }
  }
  return names.sort();
}

describe("ci shards contract", () => {
  const ci = read(".github/workflows/ci.yml");
  const coverage = read(".github/workflows/coverage.yml");
  const e2eDesktop = read(".github/workflows/e2e-desktop.yml");
  const release = read(".github/workflows/release.yml");
  const nextest = read("src-tauri/.config/nextest.toml");

  it("spells the shard count the same way everywhere across Linux, Windows, and macOS", () => {
    expect(shardProblems(ci, nextest)).toEqual([]);
  });

  it("shards release.yml Linux Rust tests with check-shard-coverage completeness and aligned nextest pins", () => {
    expect(releaseShardProblems(release, ci, nextest)).toEqual([]);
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

  it("keeps release-state.mjs REQUIRED_WORKFLOW_JOBS in exact lockstep with ci.yml, coverage.yml, and e2e-desktop.yml", () => {
    expect([...REQUIRED_WORKFLOW_JOBS["ci.yml"]].sort()).toEqual(expectedPushJobNames(ci));
    expect([...REQUIRED_WORKFLOW_JOBS["coverage.yml"]].sort()).toEqual(expectedPushJobNames(coverage));
    expect([...REQUIRED_WORKFLOW_JOBS["e2e-desktop.yml"]].sort()).toEqual(expectedPushJobNames(e2eDesktop));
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
      expect(broken("hash:${{ matrix.shard }}/4", "hash:${{ matrix.shard }}/5").length).toBeGreaterThan(0);
    });
    it("a completeness check that expects fewer shards", () => {
      has(broken("--shards 3", "--shards 2"), "expects 2 shards");
      has(broken("--shards 4", "--shards 3"), "expects 3 shards");
    });
    it("a run that is not partitioned", () => {
      has(broken(/ --partition hash:\$\{\{ matrix\.shard \}\}\/3/, ""), "whole suite");
      has(broken(/ --partition hash:\$\{\{ matrix\.shard \}\}\/4/, ""), "whole suite");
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
      has(broken("--extract-to src-tauri ", ""), "extracted at src-tauri/target");
    });
    it("a macOS build held to the limit the one-shot builds ran out of", () => {
      has(broken("    timeout-minutes: 180\n", "    timeout-minutes: 120\n"), "no more than the 120");
    });
    it("a macOS build whose archive is never uploaded", () => {
      has(broken("          name: nextest-archive-macos\n          path:", "          name: nextest-archive\n          path:"), "does not upload nextest-archive-macos");
    });
    it("a macOS build that packs no generated manifest, or packs one it never checked", () => {
      has(broken(/\n\s+test -s src-tauri\/gen\/schemas\/acl-manifests\.json[^\n]*/, ""), "nothing fails the build");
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
    it("release.yml completeness gate regressions", () => {
      const brokenRelease = (from: string | RegExp, to: string) => {
        const mutated = release.replace(from, to);
        expect(mutated, `the mutation ${String(from)} matched nothing`).not.toBe(release);
        return releaseShardProblems(mutated, ci, nextest);
      };
      has(brokenRelease("  tests-complete:\n    name:", "  tests-complete:\n    if: ${{ !cancelled() }}\n    name:"), "job-level `if`");
      has(brokenRelease("--shards 3", "--shards 2"), "expects 2 shards");
      has(brokenRelease("shard: [1, 2, 3]", "shard: [1, 2]"), "not exactly 1..3");
      has(brokenRelease(/tool: cargo-nextest@\d+\.\d+\.\d+/, "tool: cargo-nextest@0.0.1"), "do not match ci.yml");
    });
  });
});
