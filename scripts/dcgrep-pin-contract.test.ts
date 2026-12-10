import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { devmapPin } from "./devmap-pin-contract.test";

/**
 * CI builds `dcgrep` from DevCouncil at `DEVMAP_REV` for the live File Explorer
 * content-search integration tests (which fail closed under CI when `dcgrep` is
 * absent). Parallel to `scripts/devmap-pin-contract.test.ts`, this contract
 * ensures every Rust test job installs and caches `dcgrep` from the pinned
 * commit using `actions/cache/restore` + `actions/cache/save` before running
 * the Rust suite.
 */
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

/** The text of one top-level job. */
function jobText(workflow: string, id: string): string {
  return new RegExp(`\\n  ${id}:\\n([\\s\\S]*?)(?=\\n  [a-z][a-z-]*:\\n|$)`).exec(workflow)?.[1] ?? "";
}

/** True when a job runs the src-tauri Rust unit/integration test suite. */
function runsSrcTauriRustTests(job: string): boolean {
  return (
    /cargo nextest run\b/.test(job) ||
    /cargo llvm-cov\b[\s\S]*src-tauri\/Cargo\.toml/.test(job) ||
    /cargo test\b[^\n]*src-tauri\/Cargo\.toml(?![^\n]*--doc)(?![^\n]*--no-run)(?![^\n]*--ignored)/.test(job)
  );
}

export function dcgrepPinProblems(workflow: string): string[] {
  const problems: string[] = [];

  const pins = [...workflow.matchAll(/^ {2}DEVMAP_REV: (\S+)\s*$/gm)].map((m) => m[1]);
  if (pins.length !== 1) problems.push(`expected exactly one DEVMAP_REV in the workflow, found ${pins.length}`);
  else if (!/^[0-9a-f]{40}$/.test(pins[0])) problems.push(`DEVMAP_REV ${pins[0]} is not a full 40-character commit SHA`);

  const dcgrepInstalls = workflow
    .split("\n")
    .filter((l) => l.includes("cargo install --git") && l.includes("dc-grep"));
  if (dcgrepInstalls.length === 0) problems.push("no cargo install for dc-grep found");
  for (const line of dcgrepInstalls) {
    if (!line.includes('--rev "$DEVMAP_REV"')) problems.push(`a dcgrep install does not use --rev "$DEVMAP_REV": ${line.trim()}`);
    if (!line.includes("--locked")) problems.push(`a dcgrep install is not --locked: ${line.trim()}`);
  }

  const jobIds = [...workflow.matchAll(/\n {2}([a-z][a-z-]*):\n/g)].map((m) => m[1]);
  const rustTestJobs = jobIds.filter((id) => runsSrcTauriRustTests(jobText(workflow, id)));
  if (rustTestJobs.length === 0) problems.push("no Rust test job found in workflow");

  for (const id of rustTestJobs) {
    const job = jobText(workflow, id);
    const restore = job.indexOf("name: Cache dcgrep");
    const install = job.indexOf("name: Install dcgrep");
    if (restore === -1) problems.push(`${id} runs Rust tests without a 'Cache dcgrep' restore step`);
    if (install === -1) {
      problems.push(`${id} runs Rust tests without an 'Install dcgrep' step`);
      continue;
    }

    const keys = job.split("\n").filter((l) => /^\s+key: dcgrep-/.test(l));
    if (keys.length < 2 || keys.some((l) => !/\$\{\{ runner\.os \}\}-\$\{\{ runner\.arch \}\}-\$\{\{ env\.DEVMAP_REV \}\}/.test(l))) {
      problems.push(`${id} caches dcgrep on a key that does not include runner.os, runner.arch, and DEVMAP_REV`);
    }
    if (/uses: actions\/cache@/.test(job)) {
      problems.push(`${id} caches dcgrep with actions/cache, which saves only when the whole job succeeds`);
    }
    const save = [...job.matchAll(/actions\/cache\/save@[^\n]*\n(?:(?! {6}- name:)[^\n]*\n)*?\s+key: dcgrep-/g)][0]?.index ?? -1;
    if (save === -1) problems.push(`${id} never saves its dcgrep build with actions/cache/save`);
    else if (save < install) problems.push(`${id} saves its dcgrep build before Install dcgrep has completed`);

    const suiteMatch =
      /name: (?:Rust Unit & Integration Tests|Generate Rust Coverage)/.exec(job);
    if (suiteMatch && install > suiteMatch.index) {
      problems.push(`${id} runs the Rust test suite before it installs dcgrep`);
    }
  }

  return problems;
}

export function containerfileDcgrepProblems(containerfile: string): string[] {
  const problems: string[] = [];
  if (!/^ARG DEVMAP_REV=[0-9a-f]{40}\s*$/m.test(containerfile)) {
    problems.push("Containerfile.linux-test does not pin DEVMAP_REV to a full 40-character commit SHA");
  }
  const line = containerfile
    .split("\n")
    .find((l) => l.includes("cargo install --git") && l.includes("dc-grep"));
  if (!line) {
    problems.push("Containerfile.linux-test does not install dc-grep");
  } else {
    if (!line.includes('--rev "${DEVMAP_REV}"')) {
      problems.push(`Containerfile.linux-test dc-grep install does not use --rev "\${DEVMAP_REV}": ${line.trim()}`);
    }
    if (!line.includes("--locked")) {
      problems.push(`Containerfile.linux-test dc-grep install is not --locked: ${line.trim()}`);
    }
  }
  if (!containerfile.includes("dcgrep health")) {
    problems.push("Containerfile.linux-test does not verify dcgrep health after install");
  }
  return problems;
}

describe("dcgrep pin contract", () => {
  const ci = read(".github/workflows/ci.yml");
  const coverage = read(".github/workflows/coverage.yml");
  const parallel = read(".github/workflows/test-parallel.yml");
  const release = read(".github/workflows/release.yml");
  const containerfile = read("Containerfile.linux-test");

  it("installs and caches pinned dcgrep in every Rust test job in ci.yml", () => {
    expect(dcgrepPinProblems(ci)).toEqual([]);
  });

  it("holds coverage.yml, test-parallel.yml, and release.yml to the same pin and rules", () => {
    for (const [name, wf] of [
      ["coverage.yml", coverage],
      ["test-parallel.yml", parallel],
      ["release.yml", release],
    ] as const) {
      expect(dcgrepPinProblems(wf), `${name} has dcgrep pin problems`).toEqual([]);
      expect(devmapPin(wf), `${name} builds dcgrep from another commit than ci.yml`).toBe(devmapPin(ci));
    }
  });

  it("installs pinned dcgrep in Containerfile.linux-test", () => {
    expect(containerfileDcgrepProblems(containerfile)).toEqual([]);
  });

  describe("the rules fail on the shapes they are for", () => {
    const broken = (from: string | RegExp, to: string) => {
      const mutated = ci.replace(from, to);
      expect(mutated, `the mutation ${String(from)} matched nothing`).not.toBe(ci);
      return dcgrepPinProblems(mutated);
    };
    const has = (problems: string[], text: string) =>
      expect(problems).toEqual(expect.arrayContaining([expect.stringContaining(text)]));

    it("an install that ignores the pin", () => {
      has(broken('--rev "$DEVMAP_REV" dc-grep --locked', "dc-grep --locked"), 'does not use --rev "$DEVMAP_REV"');
    });

    it("an install that is not --locked", () => {
      has(broken('dc-grep --locked --root "$root"', 'dc-grep --root "$root"'), "not --locked");
    });

    it("a Rust test job that omits Install dcgrep", () => {
      has(broken("name: Install dcgrep", "name: Skip dcgrep"), "without an 'Install dcgrep' step");
    });

    it("a cache key that omits DEVMAP_REV", () => {
      has(
        broken(
          /key: dcgrep-\$\{\{ runner\.os \}\}-\$\{\{ runner\.arch \}\}-\$\{\{ env\.DEVMAP_REV \}\}/,
          "key: dcgrep-${{ runner.os }}",
        ),
        "does not include runner.os, runner.arch, and DEVMAP_REV",
      );
    });

    it("a build that is restored but never saved", () => {
      has(
        broken(/\n {6}- name: Keep the verified dcgrep build\n[\s\S]*?\n\n/, "\n\n"),
        "never saves its dcgrep build",
      );
    });

    it("a Containerfile without dc-grep", () => {
      const mutated = containerfile.replace("dc-grep", "other-crate");
      expect(containerfileDcgrepProblems(mutated)).toEqual(
        expect.arrayContaining([expect.stringContaining("does not install dc-grep")]),
      );
    });
  });
});
