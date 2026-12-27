// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * CI builds `devmap` from DevCouncil for the tests that drive the CLI (the
 * worktree-overlay and agent-bus radar cases fail with "devmap is not
 * installed" on a runner without it). The build is pinned to one commit, held
 * in `DEVMAP_REV`, and that pin is only worth anything if three things stay
 * true together: it is a full commit SHA (a branch or abbreviation moves under
 * the cache key), every install uses it, and every job that installs the CLI
 * also asks `check:vendor-schema` whether it still matches the vendored crates,
 * because a stale pin would otherwise pass quietly until a schema bump.
 *
 * Each rule is a function over the workflow text, so the self-test can show it
 * failing on the shape it is for.
 */
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

/** The text of one top-level job. */
function jobText(ci: string, id: string): string {
  return new RegExp(`\\n  ${id}:\\n([\\s\\S]*?)(?=\\n  [a-z][a-z-]*:\\n|$)`).exec(ci)?.[1] ?? "";
}

export function devmapPinProblems(ci: string): string[] {
  const problems: string[] = [];

  const pins = [...ci.matchAll(/^ {2}DEVMAP_REV: (\S+)\s*$/gm)].map((m) => m[1]);
  if (pins.length !== 1) problems.push(`expected exactly one DEVMAP_REV in the workflow, found ${pins.length}`);
  else if (!/^[0-9a-f]{40}$/.test(pins[0])) problems.push(`DEVMAP_REV ${pins[0]} is not a full 40-character commit SHA`);

  for (const line of ci.split("\n").filter((l) => l.includes("cargo install --git"))) {
    if (!line.includes('--rev "$DEVMAP_REV"')) problems.push(`an install does not use --rev "$DEVMAP_REV": ${line.trim()}`);
    if (!line.includes("--locked")) problems.push(`an install is not --locked: ${line.trim()}`);
  }

  const installing = [...ci.matchAll(/\n {2}([a-z][a-z-]*):\n/g)].map((m) => m[1]).filter((id) => jobText(ci, id).includes("name: Install devmap"));
  if (installing.length === 0) problems.push("no job installs devmap");
  // The worktree crate's cli_e2e tests drive the real CLI, so a job that runs them needs it too.
  for (const id of [...ci.matchAll(/\n {2}([a-z][a-z-]*):\n/g)].map((m) => m[1])) {
    const runsWorktreeCrate = /cargo test --manifest-path crates\/waylode-worktree\/Cargo\.toml/.test(jobText(ci, id));
    if (runsWorktreeCrate && !installing.includes(id)) problems.push(`${id} runs the worktree crate's tests without installing devmap`);
  }
  for (const id of installing) {
    const job = jobText(ci, id);
    const install = job.indexOf("name: Install devmap");
    const check = job.indexOf("bun run check:vendor-schema");
    if (check === -1) problems.push(`${id} installs devmap but never runs check:vendor-schema`);
    else if (check < install) problems.push(`${id} runs check:vendor-schema before it installs devmap`);
    // The restore and the save each name a key, and the two must both move with the pin.
    const keys = job.split("\n").filter((l) => /^\s+key: devmap-/.test(l));
    if (keys.length === 0 || keys.some((l) => !/\$\{\{ env\.DEVMAP_REV \}\}/.test(l))) problems.push(`${id} caches devmap on a key that does not include DEVMAP_REV`);
    // `actions/cache` saves in a post step that runs only if the whole job passed. These jobs'
    // suites are red on a runner more often than not, so the verified build is saved on its own.
    if (/uses: actions\/cache@/.test(job)) problems.push(`${id} caches devmap with actions/cache, which saves only when the whole job succeeds`);
    // The save whose key is devmap's: a job may save other builds too (manvi).
    const save = [...job.matchAll(/actions\/cache\/save@[^\n]*\n(?:(?! {6}- name:)[^\n]*\n)*?\s+key: devmap-/g)][0]?.index ?? -1;
    if (save === -1) problems.push(`${id} never saves its devmap build with actions/cache/save`);
    else if (check !== -1 && save < check) problems.push(`${id} saves its devmap build before check:vendor-schema has passed`);
  }
  return problems;
}

/** The workflow's one `DEVMAP_REV`, or undefined. */
export function devmapPin(workflow: string): string | undefined {
  return /^ {2}DEVMAP_REV: (\S+)\s*$/m.exec(workflow)?.[1];
}

/** The instrumented lib suite drives the CLI too, so devmap must be installed before it runs. */
export function coverageOrderProblems(coverage: string): string[] {
  // The step, not the words: a comment near the top already mentions `cargo llvm-cov`.
  const install = coverage.indexOf("name: Install devmap");
  const suite = coverage.indexOf("name: Generate Rust Coverage");
  if (suite === -1) return ["coverage.yml has no 'Generate Rust Coverage' step; this contract needs updating"];
  if (install === -1 || install > suite) return ["coverage.yml runs the instrumented suite before it installs devmap"];
  return [];
}

/**
 * Every CI job that builds `manvi` must verify Manvi shared-contract parity
 * via `check-sidecar-smoke.mjs --manvi-root` after checking out Manvi and
 * before caching the built binary.
 */
export function manviContractParityProblems(ci: string): string[] {
  const problems: string[] = [];
  const jobs = [...ci.matchAll(/\n {2}([a-z][a-z-]*):\n/g)]
    .map((m) => m[1])
    .filter((id) => jobText(ci, id).includes("name: Install manvi"));
  if (jobs.length === 0) {
    problems.push("no job installs manvi");
    return problems;
  }
  for (const id of jobs) {
    const job = jobText(ci, id);
    const checkout = job.indexOf("name: Check out Manvi at MANVI_REV");
    const smoke = job.indexOf("node scripts/check-sidecar-smoke.mjs");
    const save = [...job.matchAll(/actions\/cache\/save@[^\n]*\n(?:(?! {6}- name:)[^\n]*\n)*?\s+key: manvi-/g)][0]?.index ?? -1;
    if (checkout === -1) {
      problems.push(`${id} installs manvi without checking out Manvi at MANVI_REV`);
      continue;
    }
    if (smoke === -1) {
      problems.push(`${id} installs manvi without running check-sidecar-smoke.mjs`);
      continue;
    }
    if (smoke < checkout) {
      problems.push(`${id} runs check-sidecar-smoke.mjs before checking out Manvi`);
    }
    const smokeEnd = job.indexOf("\n      - name:", smoke);
    const smokeStep = job.slice(smoke, smokeEnd === -1 ? job.length : smokeEnd);
    if (!smokeStep.includes("--manvi-root")) {
      problems.push(`${id} runs check-sidecar-smoke.mjs without --manvi-root contract parity check`);
    }
    if (save !== -1 && save < smoke) {
      problems.push(`${id} caches manvi before check-sidecar-smoke.mjs has verified Manvi contract parity`);
    }
  }
  return problems;
}

describe("devmap pin contract", () => {
  const ci = read(".github/workflows/ci.yml");
  // The coverage workflow runs the same lib suite, so it installs the same CLI.
  const coverage = read(".github/workflows/coverage.yml");

  it("pins devmap to one full commit, installs it from that pin, and checks it against the vendored schema", () => {
    expect(devmapPinProblems(ci)).toEqual([]);
  });

  it("verifies Manvi shared-contract parity in every ci.yml job that builds manvi before caching it", () => {
    expect(manviContractParityProblems(ci)).toEqual([]);
  });

  it("holds the coverage workflow to the same rules and the same pin as ci.yml", () => {
    expect(devmapPinProblems(coverage)).toEqual([]);
    expect(devmapPin(coverage), "coverage.yml builds devmap from another commit than ci.yml").toBe(devmapPin(ci));
    expect(coverageOrderProblems(coverage)).toEqual([]);
  });

  it("builds from the commit the vendored devmap-store schema number comes from", () => {
    // The pin's schema is not readable here (DevCouncil is a different repository),
    // so the number the workflow comment states is held against the vendored one.
    const vendored = /pub const CURRENT_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)/.exec(read("src-tauri/vendored/devmap-store/src/schema.rs"))?.[1];
    const stated = /DevCouncil commit `devmap` is built from[\s\S]*?store schema (\d+)/.exec(ci)?.[1];
    expect(vendored, "vendored schema number not found").toBeDefined();
    expect(stated, `ci.yml states schema ${stated}, the vendored crates are at ${vendored}`).toBe(vendored);
  });

  it("builds devmap from the DevCouncil commit the vendored devmap crates come from", () => {
    // The schema numbers can stay put while what the CLI writes changes under
    // them: extract 101 moved the store's content_hash to a length-folded
    // identity with devmap-store still at 29. A CLI from another commit then
    // writes hashes the vendored reader rejects, and every overlay fixture
    // reads as changed since its index was built. So every pin names the
    // vendored commit itself.
    const vendor = JSON.parse(read("src-tauri/vendored/VENDOR.json")) as {
      crates: { name: string; origin: { repo: string; commit: string } }[];
    };
    const devmapCommits = new Set(
      vendor.crates.filter((c) => c.origin.repo === "devcouncil" && c.name.startsWith("devmap-")).map((c) => c.origin.commit),
    );
    expect(devmapCommits.size, `the vendored devmap crates come from ${[...devmapCommits].join(", ")}`).toBe(1);
    const [vendored] = devmapCommits;
    const pins: [string, string | undefined][] = [
      ...[".github/workflows/ci.yml", ".github/workflows/coverage.yml", ".github/workflows/test-parallel.yml", ".github/workflows/release.yml"].map(
        (path): [string, string | undefined] => [path, devmapPin(read(path))],
      ),
      ["Containerfile.linux-test", /^ARG DEVMAP_REV=(\S+)\s*$/m.exec(read("Containerfile.linux-test"))?.[1]],
    ];
    for (const [path, pin] of pins) {
      expect(pin, `${path} builds devmap from ${pin}, the vendored devmap crates come from ${vendored}`).toBe(vendored);
    }

    const sidecarPins = JSON.parse(read("sidecar-pins.json")) as { devmap_rev?: string; dc_compat_rev?: string; manvi_rev?: string };
    expect(sidecarPins.devmap_rev, "sidecar-pins.json missing 40-char devmap_rev").toMatch(/^[0-9a-f]{40}$/);
    expect(sidecarPins.devmap_rev, "sidecar-pins.json devmap_rev diverges from VENDOR.json").toBe(vendored);
    expect(sidecarPins.dc_compat_rev, "sidecar-pins.json missing 40-char dc_compat_rev").toMatch(/^[0-9a-f]{40}$/);
    expect(sidecarPins.dc_compat_rev, "sidecar-pins.json dc_compat_rev diverges from VENDOR.json").toBe(vendored);
    expect(sidecarPins.manvi_rev, "sidecar-pins.json missing 40-char manvi_rev").toMatch(/^[0-9a-f]{40}$/);
    const manviPins: [string, string | undefined][] = [
      ...[".github/workflows/ci.yml", ".github/workflows/coverage.yml", ".github/workflows/test-parallel.yml", ".github/workflows/release.yml"].map(
        (path): [string, string | undefined] => [path, /^ {2}MANVI_REV: (\S+)\s*$/m.exec(read(path))?.[1]],
      ),
      ["Containerfile.linux-test", /^ARG MANVI_REV=(\S+)\s*$/m.exec(read("Containerfile.linux-test"))?.[1]],
    ];
    for (const [path, pin] of manviPins) {
      expect(pin, `${path} builds manvi from ${pin}, sidecar-pins.json pins ${sidecarPins.manvi_rev}`).toBe(sidecarPins.manvi_rev);
    }

    // The Gusset job compiles and race-tests go/ against a DevCouncil checkout
    // of its own, so its pin has to move with every re-vendor too.
    const devcouncilPins = [...ci.matchAll(/^\s+DEVCOUNCIL_PIN: (\S+)\s*$/gm)].map((m) => m[1]);
    expect(devcouncilPins, "ci.yml DEVCOUNCIL_PIN is not sidecar-pins.json devmap_rev").toEqual([sidecarPins.devmap_rev]);

    // Headless suite packaging must read companion pins from sidecar-pins.json rather than checking out floating branches.
    const releaseWorkflow = read(".github/workflows/release.yml");
    const headlessSuite = jobText(releaseWorkflow, "headless-suite");
    expect(headlessSuite, "release.yml missing headless-suite job").not.toBe("");
    expect(headlessSuite).toContain("sidecar-pins.json");
    expect(headlessSuite).toContain("ref: ${{ steps.pins.outputs.devmap_rev }}");
    expect(headlessSuite).toContain("ref: ${{ steps.pins.outputs.manvi_rev }}");

    // Rung 3 remote source-build installs have been removed in favor of the
    // embedded `waylode-dist-manifest.json` lockfile; `tool_install/mod.rs`
    // must not reintroduce remote install pin constants or hardcoded 40-hex SHAs.
    const toolInstall = read("src-tauri/src/tool_install/mod.rs");
    expect(toolInstall).not.toMatch(/pub const (?:PUBLIC_DEVMAP_REV|MANVI_GO_REV|MANVI_GO_INSTALL)\b/);
    expect(toolInstall).not.toMatch(/pub const [A-Z0-9_]+:\s*&str\s*=\s*"[^"]*[0-9a-f]{40}/);
  });

  it("the coverage ordering rule fails on a job that installs devmap late or never", () => {
    const missing = coverage.replace("name: Install devmap", "name: Fetch devmap");
    expect(missing).not.toBe(coverage);
    expect(coverageOrderProblems(missing)).toEqual(["coverage.yml runs the instrumented suite before it installs devmap"]);
    const noSuite = coverage.replace("name: Generate Rust Coverage", "name: Something else");
    expect(noSuite).not.toBe(coverage);
    expect(coverageOrderProblems(noSuite)[0]).toContain("this contract needs updating");
  });

  describe("the rules fail on the shapes they are for", () => {
    const broken = (from: string | RegExp, to: string) => {
      const mutated = ci.replace(from, to);
      expect(mutated, `the mutation ${String(from)} matched nothing`).not.toBe(ci);
      return devmapPinProblems(mutated);
    };
    const has = (problems: string[], text: string) => expect(problems).toEqual(expect.arrayContaining([expect.stringContaining(text)]));

    it("an abbreviated or branch pin", () => {
      has(broken(/DEVMAP_REV: [0-9a-f]{40}/, "DEVMAP_REV: main"), "not a full 40-character");
      has(broken(/DEVMAP_REV: [0-9a-f]{40}/, "DEVMAP_REV: b32d2862"), "not a full 40-character");
    });
    it("an install that ignores the pin", () => {
      has(broken('--rev "$DEVMAP_REV" devmap-cli --locked', "devmap-cli --locked"), 'does not use --rev "$DEVMAP_REV"');
    });
    it("an install that is not --locked", () => {
      has(broken('devmap-cli --locked --root "$root"', 'devmap-cli --root "$root"'), "not --locked");
    });
    it("a job that installs devmap but never checks the schema", () => {
      has(broken(/\n {6}- name: Installed devmap matches the vendored schema\n {8}run: bun run check:vendor-schema\n/, "\n"), "never runs check:vendor-schema");
    });
    it("a cache key that does not move with the pin", () => {
      has(broken(/key: devmap-\$\{\{ runner\.os \}\}-\$\{\{ runner\.arch \}\}-\$\{\{ env\.DEVMAP_REV \}\}/g, "key: devmap-${{ runner.os }}"), "does not include DEVMAP_REV");
      // Only the save's key: a restore on the pin and a save under another key is a cache that never hits.
      has(broken(/(actions\/cache\/save@[^\n]*\n\s+with:\n\s+path: [^\n]*\n\s+key: devmap-)\$\{\{ runner\.os \}\}-\$\{\{ runner\.arch \}\}-\$\{\{ env\.DEVMAP_REV \}\}/, "$1${{ runner.os }}"), "does not include DEVMAP_REV");
    });
    it("a job that runs the worktree crate's tests without devmap", () => {
      has(broken(/(rust-test-macos-extras:[\s\S]*?)- name: Install devmap/, "$1- name: Fetch devmap"), "runs the worktree crate's tests without installing devmap");
    });
    it("a cache that is saved only when the whole job passes", () => {
      has(broken("uses: actions/cache/restore@", "uses: actions/cache@"), "saves only when the whole job succeeds");
    });
    it("a build that is restored but never saved, or saved before it is checked", () => {
      has(broken(/\n {6}- name: Keep the verified devmap build\n[\s\S]*?\n\n/, "\n\n"), "never saves its devmap build");
      has(broken(/(\n {6}- name: Cache devmap\n)/, "\n      - name: Early\n        uses: actions/cache/save@x\n        with:\n          path: ~/.cache/gitpulse-ci/devmap\n          key: devmap-${{ runner.os }}-${{ runner.arch }}-${{ env.DEVMAP_REV }}\n$1"), "before check:vendor-schema has passed");
      // Another build's save does not stand in for devmap's.
      has(broken(/\n {6}- name: Keep the verified devmap build\n[\s\S]*?\n\n/, "\n\n      - name: Keep another build\n        uses: actions/cache/save@x\n        with:\n          path: ~/.cache/other\n          key: other-1\n\n"), "never saves its devmap build");
    });
    it("a manvi job that omits --manvi-root or caches manvi before the parity check", () => {
      const noFlag = ci.replace('            --manvi-root "$RUNNER_TEMP/manvi-src/Manvi" \\\n', "");
      expect(noFlag).not.toBe(ci);
      has(manviContractParityProblems(noFlag), "without --manvi-root");

      const earlyCache = ci.replace(
        "      - name: Sidecar Rung 3 compatibility smoke check\n",
        "      - name: Early manvi save\n        uses: actions/cache/save@x\n        with:\n          path: ~/.cache/gitpulse-ci/manvi\n          key: manvi-${{ runner.os }}-${{ runner.arch }}-${{ env.MANVI_REV }}\n      - name: Sidecar Rung 3 compatibility smoke check\n",
      );
      expect(earlyCache).not.toBe(ci);
      has(manviContractParityProblems(earlyCache), "caches manvi before check-sidecar-smoke.mjs");
    });
  });
});
