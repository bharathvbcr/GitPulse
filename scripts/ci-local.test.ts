import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  renameSync,
  rmSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, sep } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";
import {
  HARNESS_CRATE_DIRS,
  STANDALONE_CRATES,
  cargoArgsForMode,
} from "./check-rust-crates.mjs";
import {
  EXIT_SCRATCH_NOT_REMOVED,
  EXIT_TREE_UNSTABLE,
  GATES,
  cargoMetadata,
  cleanupProblem,
  commandLine,
  evaluateGateResult,
  execute,
  main,
  productionScratchContext,
  runGates,
  skipReason,
  summarize,
  wantsKeep,
  workingTreeId,
} from "./ci-local.mjs";

/**
 * The local gate has to be told what actually runs remotely, or it drifts into
 * answering a different question than the one the developer is asking it.
 *
 * These derive the workflows' own commands rather than restating them, so a
 * step added to CI fails here instead of passing locally and failing on the
 * runner — which is the specific way this repository lost a release: the
 * WKWebView sweep was a CI step with no local counterpart, so the engine that
 * produced the only failure was the one engine nobody could run before pushing.
 */
const workflow = (name: string) =>
  readFileSync(new URL(`../.github/workflows/${name}`, import.meta.url), "utf8");

/** Collapse shell backslash line continuations so multi-line workflow commands match as one line. */
function collapseContinuations(text: string): string {
  return text.replace(/[ \t]*\\\r?\n[ \t]*/g, " ");
}

/**
 * Gate commands a workflow (or a cover string) invokes through Bun:
 * - `bun run <script>` -> `<script>`
 * - `bun --cwd <dir> [run] <script>` (excluding `install`) -> `bun --cwd <dir> <script>`
 * - `bun x vitest ...` / `bunx vitest ...` -> normalized `bun x vitest ...`
 *
 * Bare `bun test` is Bun's own test runner, not the `test` script, so it is
 * deliberately not matched. Comment lines are ignored, and shell `\` line
 * continuations are folded so multi-line `bun x vitest` invocations are captured
 * as one command.
 */
function npmScripts(text: string): Set<string> {
  const found = new Set<string>();
  const logical = text
    .split(/\r?\n/)
    .filter((line) => !/^\s*#/.test(line))
    .join("\n")
    .replace(/\\\r?\n\s*/g, " ");

  for (const match of logical.matchAll(/\bbun run ([\w:.-]+)/g)) {
    found.add(match[1]);
  }
  for (const match of logical.matchAll(/\bbun\s+--cwd(?:=|\s+)([^\s'"]+)(?:\s+run)?\s+([\w:.-]+)/g)) {
    if (match[2] === "install") continue;
    found.add(`bun --cwd ${match[1]} ${match[2]}`);
  }
  for (const match of logical.matchAll(/\bbun(?:\s+x|x)\s+vitest\b[^\n;&|]*/g)) {
    const normalized = match[0].replace(/^bunx\b/, "bun x").replace(/\s+/g, " ").trim();
    found.add(normalized);
  }
  return found;
}

/** `bun --cwd <dir> <script>` invocations (excluding `bun install`). */
function bunCwdCommands(text: string): Set<string> {
  const found = new Set<string>();
  for (const match of collapseContinuations(text).matchAll(/\bbun --cwd (\S+) ([\w:.-]+)/g)) {
    found.add(`bun --cwd ${match[1]} ${match[2]}`);
  }
  return found;
}

/** `bun x ...` invocations after collapsing line continuations. */
function bunXCommands(text: string): Set<string> {
  const found = new Set<string>();
  for (const match of collapseContinuations(text).matchAll(/\bbun x ([^\n;|&]+)/g)) {
    found.add(`bun x ${match[1].trim()}`);
  }
  return found;
}

/** Rust doctest commands (`cargo test ... --doc ...`). */
function rustDoctestCommands(text: string): Set<string> {
  const found = new Set<string>();
  for (const match of collapseContinuations(text).matchAll(/\bcargo test\b[^\n;|&]*--doc\b[^\n;|&]*/g)) {
    found.add(match[0].trim());
  }
  return found;
}

/** Ignored Rust test commands (`cargo test ... --ignored ...`). */
function rustIgnoredCommands(text: string): Set<string> {
  const found = new Set<string>();
  for (const match of collapseContinuations(text).matchAll(/\bcargo test\b[^\n;|&]*--ignored\b[^\n;|&]*/g)) {
    found.add(match[0].trim().replace(/\s+2>(?:&1)?$/, ""));
  }
  return found;
}

/** Go vet and test commands (`go vet ...`, `go test ...`). */
function goCheckCommands(text: string): Set<string> {
  const found = new Set<string>();
  for (const match of collapseContinuations(text).matchAll(/^[ \t]*(go (?:vet|test)\b[^\n;|&]*)/gm)) {
    found.add(match[1].trim());
  }
  return found;
}

const PUSH_WORKFLOWS = ["ci.yml", "coverage.yml"];
const ALL_WORKFLOWS = ["ci.yml", "coverage.yml", "release.yml", "e2e-desktop.yml"];
const CENTRALIZED_SUITE_SCRIPTS = [
  "typecheck:core",
  "test:core",
  "typecheck:mobile",
  "test:mobile",
  "test:e2e:portable",
] as const;

/** Every npm script or Bun gate command this runner would invoke, directly or by declared cover. */
function gateScripts(): Set<string> {
  const found = new Set<string>();
  for (const gate of GATES) {
    if (gate.program === "bun" && gate.args[0] === "run") {
      found.add(gate.args[1]);
    }
    for (const covered of gate.covers ?? []) {
      for (const script of npmScripts(covered)) found.add(script);
    }
  }
  return found;
}

/** Every command string declared on GATES, either as the executed command or in `covers`. */
function gateCoveredCommands(): Set<string> {
  const found = new Set<string>();
  for (const gate of GATES) {
    found.add(commandLine(gate));
    for (const covered of gate.covers ?? []) {
      found.add(covered);
    }
  }
  return found;
}

/** Workflow Bun gate commands missing from `covered`. */
function missingWorkflowGates(workflowTexts: string[], covered: Set<string>): string[] {
  const remote = new Set<string>();
  for (const text of workflowTexts) {
    for (const gate of npmScripts(text)) remote.add(gate);
  }
  return [...remote].filter((gate) => !covered.has(gate)).sort();
}

describe("ci:local mirrors the workflows it stands in for", () => {
  it("runs every npm gate the push workflows run", () => {
    const pushTexts = PUSH_WORKFLOWS.map((file) => workflow(file));
    const remote = new Set<string>();
    for (const text of pushTexts) {
      for (const script of npmScripts(text)) remote.add(script);
    }
    // `bun install` is dependency installation, not a gate, and is not a
    // `bun run` script, so it never enters this set. Nothing is exempt.
    expect(remote.size).toBeGreaterThan(5);

    const local = gateScripts();
    const missing = missingWorkflowGates(pushTexts, local);
    expect(missing).toEqual([]);
  });

  it("flags an uncovered bun --cwd or bun x vitest step in a workflow", () => {
    const local = gateScripts();
    expect(
      missingWorkflowGates(
        [
          "      - name: Uncovered subpackage check\n" +
            "        run: |\n" +
            "          bun install --frozen-lockfile --cwd packages/new-pkg\n" +
            "          bun --cwd packages/new-pkg install --frozen-lockfile\n" +
            "          bun --cwd packages/new-pkg typecheck\n" +
            "          bun --cwd packages/new-pkg test\n",
        ],
        local,
      ),
    ).toEqual(["bun --cwd packages/new-pkg test", "bun --cwd packages/new-pkg typecheck"]);

    expect(
      missingWorkflowGates(
        [
          "      - name: Uncovered vitest step\n" +
            "        run: |\n" +
            "          bun x vitest run --config vitest.e2e.config.ts \\\n" +
            "            tests/e2e/tier2-boundary-corner.test.ts\n",
        ],
        local,
      ),
    ).toEqual(["bun x vitest run --config vitest.e2e.config.ts tests/e2e/tier2-boundary-corner.test.ts"]);
  });

  it("runs all five centralized suite scripts in release.yml tests-frontend job and in GATES after build", () => {
    const release = workflow("release.yml");
    const testsJobStart = release.indexOf("\n  tests-frontend:\n");
    expect(testsJobStart).toBeGreaterThan(-1);
    const nextJobOffset = release.slice(testsJobStart + 1).search(/\n  [a-z][a-z0-9_-]*:\n/);
    const testsJob = nextJobOffset < 0
      ? release.slice(testsJobStart)
      : release.slice(testsJobStart, testsJobStart + 1 + nextJobOffset);

    expect(testsJob).toContain("bun install --frozen-lockfile --cwd packages/waylode-core");
    expect(testsJob).toContain("bun install --frozen-lockfile --cwd apps/mobile");
    const releaseScripts = npmScripts(testsJob);
    for (const script of CENTRALIZED_SUITE_SCRIPTS) {
      expect(releaseScripts.has(script), `release.yml tests-frontend job is missing bun run ${script}`).toBe(true);
    }

    const buildIndex = GATES.findIndex((gate) => gate.id === "build");
    expect(buildIndex).toBeGreaterThan(-1);
    expect(GATES.slice(buildIndex + 1, buildIndex + 6).map((gate) => gate.id)).toEqual([
      "core-typecheck",
      "core-tests",
      "mobile-typecheck",
      "mobile-tests",
      "e2e-portable",
    ]);

    for (const failingId of ["core-typecheck", "core-tests", "mobile-typecheck", "mobile-tests", "e2e-portable"]) {
      const lines: string[] = [];
      const code = execute({
        platform: "darwin",
        log: (line: string) => lines.push(line),
        readTree: () => ({ ok: true, id: "a".repeat(40) }),
        run: (g) => ({ ok: g.id !== failingId, detail: g.id === failingId ? "exit 1" : "exit 0", ms: 1 }),
      });
      expect(code).toBe(1);
      expect(lines.some((line) => line.startsWith("Tested-tree:"))).toBe(false);
    }
  });

  it("claims no coverage of a step the workflows no longer run", () => {
    const everywhere = new Set<string>();
    for (const file of ALL_WORKFLOWS) {
      for (const script of npmScripts(workflow(file))) everywhere.add(script);
    }
    const claimed = new Set<string>();
    for (const gate of GATES) {
      for (const covered of gate.covers ?? []) {
        for (const script of npmScripts(covered)) claimed.add(script);
      }
    }
    expect(claimed.size).toBeGreaterThan(5);
    const stale = [...claimed].filter((script) => !everywhere.has(script)).sort();
    expect(stale).toEqual([]);

    // Every verbatim command declared in gate.covers (including non-npm commands
    // such as actionlint, cargo fmt/clippy/nextest/test) must still appear in at
    // least one tracked workflow so non-npm covers entries cannot silently rot.
    const allTexts = ALL_WORKFLOWS.map((file) => collapseContinuations(workflow(file)));
    for (const gate of GATES) {
      for (const covered of gate.covers ?? []) {
        expect(
          allTexts.some((text) => text.includes(covered)),
          `stale gate cover on ${gate.id}: ${covered}`,
        ).toBe(true);
      }
    }
  });

  it("covers every bun --cwd and bun x gate the push workflows run", () => {
    const remote = new Set<string>();
    for (const file of PUSH_WORKFLOWS) {
      const text = workflow(file);
      for (const cmd of bunCwdCommands(text)) remote.add(cmd);
      for (const cmd of bunXCommands(text)) remote.add(cmd);
    }
    // The core, mobile and portable E2E suites now run through named root
    // scripts (`bun run typecheck:core` ...), so this set may be empty; any raw
    // `bun --cwd` / `bun x` step added later must still be covered by a gate.
    const local = gateCoveredCommands();
    const missing = [...remote].filter((cmd) => !local.has(cmd)).sort();
    expect(missing).toEqual([]);
  });

  it("covers Rust doctests and the Unix-only ignored descriptor-inheritance test from ci.yml", () => {
    const ci = workflow("ci.yml");
    const doctests = rustDoctestCommands(ci);
    const ignored = rustIgnoredCommands(ci);
    expect(doctests.size).toBeGreaterThan(0);
    expect(ignored.size).toBeGreaterThan(0);

    const local = gateCoveredCommands();
    const missing = [...doctests, ...ignored].filter((cmd) => !local.has(cmd)).sort();
    expect(missing).toEqual([]);

    const descGate = GATES.find((g) => g.id === "cargo-descriptor-inheritance");
    expect(descGate).toBeDefined();
    expect(descGate?.expectStdout).toBe("test result: ok. 1 passed");
    // A renamed test that exits 0 with 0 passed must fail, matching ci.yml's grep check.
    expect(
      evaluateGateResult(descGate!, { status: 0, stdout: "test result: ok. 0 passed; 0 failed\n" }, 10).ok,
    ).toBe(false);
    expect(
      evaluateGateResult(descGate!, { status: 0, stdout: "test result: ok. 1 passed; 0 failed\n" }, 10).ok,
    ).toBe(true);
  });

  it("covers every go vet and go test command ci.yml runs", () => {
    const goCommands = goCheckCommands(workflow("ci.yml"));
    expect([...goCommands].sort()).toEqual([
      "go test -count=1 ./...",
      "go test -race -tags gusset -count=1 ./...",
      "go vet -tags gusset ./...",
      "go vet ./...",
    ]);
    const local = gateCoveredCommands();
    const missing = [...goCommands].filter((cmd) => !local.has(cmd)).sort();
    expect(missing).toEqual([]);
  });

  it("carries the Rust gates ci.yml runs, over the same manifest", () => {
    const ci = workflow("ci.yml");
    expect(ci).toContain("cargo fmt");
    expect(ci).toContain("cargo clippy");
    const cargo = GATES.filter((gate) => gate.program === "cargo").map(commandLine);
    expect(cargo.some((line) => line.startsWith("cargo fmt"))).toBe(true);
    expect(cargo.some((line) => line.startsWith("cargo clippy"))).toBe(true);
    expect(cargo.some((line) => line.includes("llvm-cov"))).toBe(true);
    // src-tauri is the main workspace; the GTK-free headless test harness is the
    // one standalone crate ci.yml lints directly (rust-headless job). Every
    // other standalone crate goes through check:rust-crates:* below.
    const manifests = ["src-tauri/Cargo.toml", "crates/waylode-headless-tests/Cargo.toml"];
    for (const line of cargo) {
      expect(manifests.some((manifest) => line.includes(manifest))).toBe(true);
    }
  });

  // Standalone crates outside src-tauri are checked through the shared runner
  // scripts so ci.yml, release.yml, and ci:local cannot drift.
  it.each([
    "crates/waylode-worktree",
    "crates/waylode-gate-proxy",
    "src-tauri/crates/waylode-vt",
    "src-tauri/crates/waylode-protocol",
  ])("builds and tests %s through the shared check:rust-crates:* gates", (crateDir) => {
    const manifest = `${crateDir}/Cargo.toml`;
    const entry = STANDALONE_CRATES.find((c) => c.dir === crateDir);
    expect(entry).toBeDefined();
    expect(entry?.manifest).toBe(manifest);

    const ci = workflow("ci.yml");
    for (const mode of ["fmt", "clippy", "test"] as const) {
      const script = `bun run check:rust-crates:${mode}`;
      expect(ci).toContain(script);
      const gate = GATES.find((g) => commandLine(g) === script);
      expect(gate, `missing ci:local gate for ${script}`).toBeDefined();
      expect(gate?.covers).toContain(script);

      const args = cargoArgsForMode(manifest, mode);
      expect(args[0]).toBe(mode);
      if (mode !== "fmt") expect(args).toContain("--locked");
    }
  });

  it("discovers every standalone crate under crates/ and src-tauri/crates/ so none are silently omitted", () => {
    const repoRoot = new URL("..", import.meta.url);
    const EXCLUDED_STANDALONE_CRATES = new Set<string>(HARNESS_CRATE_DIRS.map((dir) => `${dir}/Cargo.toml`));
    const discovered: string[] = [];
    for (const parent of ["crates", "src-tauri/crates"]) {
      const parentUrl = new URL(`${parent}/`, repoRoot);
      if (!existsSync(parentUrl)) continue;
      for (const entry of readdirSync(parentUrl, { withFileTypes: true })) {
        if (!entry.isDirectory()) continue;
        const manifest = `${parent}/${entry.name}/Cargo.toml`;
        if (existsSync(new URL(manifest, repoRoot)) && !EXCLUDED_STANDALONE_CRATES.has(manifest)) {
          discovered.push(manifest);
        }
      }
    }
    discovered.sort();
    expect(discovered).toContain("src-tauri/crates/waylode-protocol/Cargo.toml");

    const ci = workflow("ci.yml");
    const release = workflow("release.yml");
    const registered = new Set(STANDALONE_CRATES.map((c) => c.manifest));

    // Every discovered crate is in the shared runner's registry, and every
    // pipeline runs that runner, so no standalone crate can be skipped.
    for (const manifest of discovered) {
      expect(registered.has(manifest), `scripts/check-rust-crates.mjs missing ${manifest}`).toBe(true);
    }
    for (const verb of ["fmt", "clippy", "test"]) {
      const script = `bun run check:rust-crates:${verb}`;
      expect(ci, `ci.yml missing standalone crate step: ${script}`).toContain(script);
      expect(release, `release.yml missing standalone crate step: ${script}`).toContain(script);
      expect(
        GATES.some((gate) => commandLine(gate) === script),
        `scripts/ci-local.mjs missing gate for ${script}`,
      ).toBe(true);
    }
  });

  it("runs the WKWebView sweep CI runs, and only where it can", () => {
    expect(workflow("ci.yml")).toContain("bun run test:webkit:all");
    const webkit = GATES.find((gate) => gate.id === "webkit-regressions");
    expect(webkit).toBeDefined();
    expect(webkit?.onlyOn).toBe("darwin");
    expect(skipReason(webkit!, "darwin")).toBeNull();
    expect(skipReason(webkit!, "linux")).toMatch(/needs darwin/);
  });

  it("gates vendored crates on local edits, never on upstream drift alone", () => {
    // Bare `--check` fails whenever DevCouncil commits, with no change here,
    // so it is the post-refresh question, not a gate. CI and this runner both
    // run the edit check, through the same script so they cannot diverge.
    const scripts = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8"))
      .scripts as Record<string, string>;
    expect(scripts["check:vendor-edits"]).toBe("node scripts/vendor-crates.mjs --check --allow-drift");
    expect(scripts["vendor:check"]).toBe("node scripts/vendor-crates.mjs --check");
    expect(workflow("ci.yml")).toContain("bun run check:vendor-edits");
    const gate = GATES.find((g) => g.id === "vendor-edits");
    expect(gate && commandLine(gate)).toBe("bun run check:vendor-edits");
    expect(gate?.local).toBeUndefined();
  });

  it("gates the design rules in strict mode, through a package.json script that exists", () => {
    const gate = GATES.find((g) => g.id === "design-lint");
    expect(gate).toBeDefined();
    expect(commandLine(gate!)).toBe("bun run design:gate");
    expect(gate?.local).toBeUndefined();
    expect(gate?.covers).toEqual(["bun run design:gate"]);
    const activeRunCommands = (file: string, jobId: string): string[] => {
      const root = parseWorkflowYaml(workflow(file));
      if (!(root instanceof Map)) return [];
      const jobs = root.get("jobs");
      if (!(jobs instanceof Map)) return [];
      const targetJob = jobs.get(jobId);
      if (!(targetJob instanceof Map)) return [];
      const jobSteps = targetJob.get("steps");
      if (!Array.isArray(jobSteps)) return [];
      return jobSteps.flatMap((step) => {
        if (!(step instanceof Map)) return [];
        const run = step.get("run");
        return run && !Array.isArray(run) && !(run instanceof Map) && run.kind === "scalar" ? [run.value.trim()] : [];
      });
    };
    expect(activeRunCommands("ci.yml", "design-lint")).toContain("bun run design:gate");
    expect(activeRunCommands("release.yml", "tests-frontend")).toContain("bun run design:gate");
    const scripts = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")).scripts as Record<string, string>;
    expect(scripts["design:gate"]).toBe("node scripts/design-lint.mjs --strict");
    // A failing design gate fails the run, like any other gate.
    const outcomes = runGates(GATES, { run: (g) => ({ ok: g.id !== "design-lint", detail: "", ms: 0 }), platform: "darwin", log: () => {} });
    expect(outcomes.filter((o) => o.status === "failed").map((o) => o.gate.id)).toEqual(["design-lint"]);
  });

  it("passes the flags that stop one failing test binary hiding the rest and tracks both sharded ci.yml and release.yml", () => {
    // ci.yml spells out why: without --no-fail-fast cargo stops at the first
    // failing test binary, so the rest never run and the job reports one
    // failure when there may be several.
    const rust = GATES.find((gate) => gate.id === "cargo-tests");
    expect(commandLine(rust!)).toContain("--no-fail-fast");
    expect(commandLine(rust!)).toContain("--locked");
    const ci = workflow("ci.yml");
    const release = workflow("release.yml");
    expect(ci).toContain("--no-fail-fast");
    for (const covered of rust?.covers ?? []) {
      expect(ci.includes(covered) || release.includes(covered), `stale cargo-tests cover: ${covered}`).toBe(true);
    }
  });
});

describe("a failing gate does not hide the ones after it", () => {
  const stub = (failing: string[]) => (gate: { id: string }) => ({
    ok: !failing.includes(gate.id),
    detail: failing.includes(gate.id) ? "exit 1" : "exit 0",
    ms: 1,
  });

  it("runs every later gate after one fails", () => {
    const ran: string[] = [];
    const outcomes = runGates(GATES, {
      platform: "darwin",
      log: () => {},
      run: (gate) => {
        ran.push(gate.id);
        return stub(["ipc-contract"])(gate);
      },
    });
    expect(ran).toEqual(GATES.map((gate) => gate.id));
    expect(outcomes.filter((o) => o.status === "failed").map((o) => o.gate.id)).toEqual([
      "ipc-contract",
    ]);
    expect(outcomes.filter((o) => o.status === "passed")).toHaveLength(GATES.length - 1);
  });

  it("reports every failure in one run, not one per push", () => {
    const outcomes = runGates(GATES, {
      platform: "darwin",
      log: () => {},
      run: stub(["ipc-contract", "cargo-clippy", "build"]),
    });
    const failed = outcomes.filter((o) => o.status === "failed").map((o) => o.gate.id).sort();
    expect(failed).toEqual(["build", "cargo-clippy", "ipc-contract"]);
    const report = summarize(outcomes);
    for (const id of failed) {
      expect(report).toContain(commandLine(GATES.find((gate) => gate.id === id)!));
    }
    expect(report).toContain("3 failed");
  });
});

describe("a gate that could not run never reads like one that passed", () => {
  it("marks the WKWebView sweep skipped off macOS and names it in the summary", () => {
    const outcomes = runGates(GATES, {
      platform: "linux",
      log: () => {},
      run: () => ({ ok: true, detail: "exit 0", ms: 1 }),
    });
    const webkit = outcomes.find((o) => o.gate.id === "webkit-regressions");
    expect(webkit?.status).toBe("skipped");
    expect(webkit?.status).not.toBe("passed");

    const report = summarize(outcomes);
    expect(report).toContain("SKIP");
    expect(report).toContain("1 skipped");
    // Counted is not enough: the reader has to see which coverage they lost.
    expect(report).toContain("not run here: Native renderer regressions (WKWebView)");
  });

  it("counts a skip apart from a pass in the totals", () => {
    const outcomes = runGates(GATES, {
      platform: "linux",
      log: () => {},
      run: () => ({ ok: true, detail: "exit 0", ms: 1 }),
    });
    const report = summarize(outcomes);
    expect(report).toContain(`${GATES.length - 1} passed`);
    expect(report).not.toContain(`${GATES.length} passed`);
  });

  it("skips the Unix-only descriptor-inheritance gate on Windows while Linux still skips only WKWebView", () => {
    const descGate = GATES.find((g) => g.id === "cargo-descriptor-inheritance");
    expect(descGate).toBeDefined();
    expect(skipReason(descGate!, "win32")).toMatch(/win32/);
    expect(skipReason(descGate!, "linux")).toBeNull();
    expect(skipReason(descGate!, "darwin")).toBeNull();

    const winOutcomes = runGates(GATES, {
      platform: "win32",
      log: () => {},
      run: () => ({ ok: true, detail: "exit 0", ms: 1 }),
    });
    const winSkipped = winOutcomes.filter((o) => o.status === "skipped").map((o) => o.gate.id).sort();
    expect(winSkipped).toEqual(["cargo-descriptor-inheritance", "webkit-regressions"]);
    const winReport = summarize(winOutcomes);
    expect(winReport).toContain(`${GATES.length - 2} passed`);
    expect(winReport).toContain("2 skipped");

    const linuxOutcomes = runGates(GATES, {
      platform: "linux",
      log: () => {},
      run: () => ({ ok: true, detail: "exit 0", ms: 1 }),
    });
    const linuxSkipped = linuxOutcomes.filter((o) => o.status === "skipped").map((o) => o.gate.id);
    expect(linuxSkipped).toEqual(["webkit-regressions"]);
  });
});

describe("a report left by an earlier run is not read as this run's", () => {
  const withRoot = (body: (root: string) => void) => {
    const root = mkdtempSync(join(tmpdir(), "ci-local-reports-"));
    try {
      body(root);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  };
  const plant = (root: string, report: string) => {
    mkdirSync(join(root, report, ".."), { recursive: true });
    writeFileSync(join(root, report), "TN:\nend_of_record\n");
  };

  it("removes a gate's reports before it runs, so a run that writes none leaves none for the floor", () => {
    withRoot((root) => {
      plant(root, "lcov.info");
      plant(root, join("coverage", "lcov.info"));
      const seenByFloor: boolean[] = [];
      runGates(GATES, {
        platform: "darwin",
        log: () => {},
        root,
        // Every gate "fails" without writing, as cargo llvm-cov does when a test fails.
        run: (gate) => {
          if (gate.id === "coverage-floor") {
            seenByFloor.push(existsSync(join(root, "lcov.info")), existsSync(join(root, "coverage", "lcov.info")));
          }
          return { ok: gate.id === "coverage-floor", detail: "exit 101", ms: 1 };
        },
      });
      expect(seenByFloor).toEqual([false, false]);
    });
  });

  it("keeps the report the gate itself writes", () => {
    withRoot((root) => {
      plant(root, "lcov.info");
      runGates(GATES, {
        platform: "darwin",
        log: () => {},
        root,
        run: (gate) => {
          if (gate.id === "cargo-tests") plant(root, "lcov.info");
          return { ok: true, detail: "exit 0", ms: 1 };
        },
      });
      expect(existsSync(join(root, "lcov.info"))).toBe(true);
    });
  });

  it("declares, before the floor, every report check:coverage reads", () => {
    const floor = GATES.findIndex((gate) => gate.id === "coverage-floor");
    const produced = GATES.slice(0, floor).flatMap((gate) => gate.produces ?? []);
    // scripts/check-coverage-floor.mjs's defaults.
    expect(produced).toEqual(expect.arrayContaining(["coverage/lcov.info", "lcov.info"]));
  });

  it("leaves files alone when no root is given", () => {
    withRoot((root) => {
      plant(root, "lcov.info");
      runGates(GATES, { platform: "darwin", log: () => {}, run: () => ({ ok: true, detail: "exit 0", ms: 1 }) });
      expect(existsSync(join(root, "lcov.info"))).toBe(true);
    });
  });
});

/**
 * `cargo llvm-cov nextest` leaves ~50 GiB in `<target>/llvm-cov-target`. The
 * runner removes it itself, once the last gate that reads what the test gate
 * produced has run. These tests drive `runGates` over a temp repository and
 * fake gates, so nothing here builds, or deletes, anything real.
 */

const KEEP = "CI_LOCAL_KEEP_COVERAGE_BUILD";
const MANIFEST = "src-tauri/Cargo.toml";

type Gate = (typeof GATES)[number];
type Outcome = ReturnType<typeof runGates>[number];
const gate = (id: string, extra: Partial<Gate> = {}): Gate => ({
  id,
  name: id,
  program: "fake",
  args: [],
  ...extra,
});
const OWNER = gate("owner", {
  produces: ["lcov.info"],
  scratch: [{ kind: "cargo-llvm-cov", manifest: MANIFEST }],
});
const READER = gate("reader", { reads: ["lcov.info"] });
const OTHER = gate("other");

const ok = { ok: true, detail: "exit 0", ms: 1 };
const bad = { ok: false, detail: "exit 101", ms: 1, exitCode: 101 };
// The machine's cargo slot gate giving up: cargo never ran.
const noSlot = { ok: false, detail: "exit 75", ms: 1, exitCode: 75 };

let root: string;
let outside: string;
const cleanups: string[] = [];

/** pid to start time of the processes the fake `ps` shows alive. */
const liveProcesses = new Map<number, string>();
const processStart = (pid: number) => liveProcesses.get(pid) ?? null;

beforeEach(() => {
  root = realpathSync(mkdtempSync(join(tmpdir(), "ci-local-scratch-root-")));
  outside = realpathSync(mkdtempSync(join(tmpdir(), "ci-local-scratch-out-")));
  cleanups.push(root, outside);
  liveProcesses.clear();
  liveProcesses.set(process.pid, "this-run-started");
});

/**
 * The only way a test reaches a real delete: inside a temp directory this test
 * created, never the temp directory itself, never anything else. Every scratch
 * context in this file gets it by default, so a test that points the runner at
 * the real home directory (or anything else) hits a throw, not `rmSync`.
 */
const guardedRemove = (dir: string) => {
  const real = realpathSync(dir);
  if (![root, outside].some((base) => real.startsWith(`${base}${sep}`))) {
    throw new Error(`test guard: refusing to really delete ${dir}, which is not inside a temp directory this test made`);
  }
  rmSync(real, { recursive: true, force: false });
};
afterEach(() => {
  for (const dir of cleanups.splice(0)) rmSync(dir, { recursive: true, force: true });
});

const plant = (dir: string, files: Record<string, string> = { "debug/deps/x.rlib": "x".repeat(4096) }) => {
  for (const [name, body] of Object.entries(files)) {
    mkdirSync(join(dir, name, ".."), { recursive: true });
    writeFileSync(join(dir, name), body);
  }
};
/**
 * Makes a planted tree look like it was built an hour ago. A directory that
 * predates a run really is older than the run, and the run's own write must be
 * able to move a timestamp: on NTFS a timestamp comes from a clock that ticks
 * about every 15 ms, so a write made within the same tick as the planting
 * leaves the directory's mtime equal and the change goes unseen.
 */
const backdate = (dir: string) => {
  const then = new Date(Date.now() - 3_600_000);
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) backdate(join(dir, entry.name));
    else utimesSync(join(dir, entry.name), then, then);
  }
  utimesSync(dir, then, then);
};
const defaultDir = () => join(root, "src-tauri", "target", "llvm-cov-target");

/** What `cargo metadata` would say, for a repo whose target dir is src-tauri/target. */
const metadata = (targetDirectory = join(root, "src-tauri", "target"), buildDirectory = targetDirectory) =>
  () => ({ targetDirectory, buildDirectory });

const scratchOptions = (env: Record<string, string> = {}, cargoMetadata = metadata()) => ({
  env,
  cargoMetadata,
  home: join(outside, "home"),
  listProcesses: () => "",
  processStart,
  remove: guardedRemove,
});

const run = (
  gates: Gate[],
  options: {
    env?: Record<string, string>;
    cargoMetadata?: ReturnType<typeof metadata>;
    results?: Record<string, typeof ok>;
    onRun?: (id: string) => void;
  } = {},
) => {
  const lines: string[] = [];
  const outcomes = runGates(gates, {
    platform: "darwin",
    root,
    log: (line: string) => lines.push(line),
    scratch: scratchOptions(options.env, options.cargoMetadata),
    run: (g) => {
      options.onRun?.(g.id);
      return options.results?.[g.id] ?? ok;
    },
  });
  return { outcomes, lines, report: summarize(outcomes) };
};

const firstCleanup = (outcomes: Outcome[]) => {
  const [found] = outcomes.flatMap((o) => o.cleanups ?? []);
  if (found === undefined) throw new Error("no cleanup was recorded on any outcome");
  return found;
};

describe("the coverage build is removed once nothing needs it", () => {
  it("keeps it through the gate that reads the report, then deletes it, leaving lcov.info", () => {
    const seen: Record<string, boolean[]> = {};
    run([OWNER, OTHER, READER, OTHER].map((g, i) => (i === 3 ? gate("after") : g)), {
      onRun: (id) => {
        if (id === "owner") {
          plant(defaultDir());
          writeFileSync(join(root, "lcov.info"), "TN:\nend_of_record\n");
        }
        seen[id] = [existsSync(defaultDir()), existsSync(join(root, "lcov.info"))];
      },
    });
    // The reader still sees both; the next gate sees no build directory and the report.
    expect(seen.reader).toEqual([true, true]);
    expect(seen.other).toEqual([true, true]);
    expect(seen.after).toEqual([false, true]);
    expect(existsSync(defaultDir())).toBe(false);
    expect(readFileSync(join(root, "lcov.info"), "utf8")).toContain("end_of_record");
  });

  it("deletes it right after its gate when no later gate reads that gate's reports", () => {
    const seen: Record<string, boolean> = {};
    run([OWNER, gate("next")], {
      onRun: (id) => {
        if (id === "owner") plant(defaultDir());
        seen[id] = existsSync(defaultDir());
      },
    });
    expect(seen.next).toBe(false);
  });

  it("deletes it when the gate that wrote it failed, and when the reader failed", () => {
    run([OWNER, READER], {
      results: { owner: bad, reader: bad },
      onRun: (id) => id === "owner" && plant(defaultDir()),
    });
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("deletes it when a later gate throws and the run is abandoned", () => {
    expect(() =>
      run([OWNER, READER, gate("boom")], {
        onRun: (id) => {
          if (id === "owner") plant(defaultDir());
          if (id === "boom") throw new Error("runner blew up");
        },
      }),
    ).toThrow("runner blew up");
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("deletes it when the run is cut short before the reader ever runs", () => {
    expect(() =>
      run([OWNER, gate("boom"), READER], {
        onRun: (id) => {
          if (id === "owner") plant(defaultDir());
          if (id === "boom") throw new Error("interrupted");
        },
      }),
    ).toThrow("interrupted");
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("does nothing when the gate was skipped, so nothing it did not make is deleted", () => {
    plant(defaultDir());
    const wrongPlatform: Gate = { ...OWNER, onlyOn: "linux" };
    runGates([wrongPlatform], {
      platform: "darwin",
      root,
      log: () => {},
      scratch: scratchOptions(),
      run: () => ok,
    });
    expect(existsSync(defaultDir())).toBe(true);
  });

  it("does nothing unless the caller opts in with a scratch context", () => {
    plant(defaultDir());
    runGates([OWNER, READER], { platform: "darwin", root, log: () => {}, run: () => ok });
    expect(existsSync(defaultDir())).toBe(true);
  });

  it("reports what it removed and how much, on the gate that owned it and in the summary", () => {
    const { outcomes, lines, report } = run([OWNER, READER], {
      onRun: (id) => id === "owner" && plant(defaultDir(), { "a.bin": "x".repeat(10_000), "b/c.bin": "y".repeat(20_000) }),
    });
    const done = firstCleanup(outcomes);
    expect(done.status).toBe("removed");
    expect(done.dir).toBe(defaultDir());
    expect(done.bytes ?? 0).toBeGreaterThanOrEqual(30_000);
    expect(report).toMatch(/removed .*llvm-cov-target/);
    expect(report).toMatch(/freed/i);
    expect(lines.join("\n")).toMatch(/removed/);
    // Cleanup is not a gate: the gate list and its counts are unchanged.
    expect(outcomes).toHaveLength(2);
    expect(report).toContain("2 passed");
  });

  it("says plainly when a gate that did not pass left nothing to remove", () => {
    const { outcomes, report } = run([OWNER], { results: { owner: bad } });
    expect(firstCleanup(outcomes).status).toBe("absent");
    expect(report).toMatch(/nothing to remove/i);
    expect(report).not.toMatch(/NOT REMOVED/);
  });
});

describe("keeping the build for an incremental rebuild", () => {
  it(`${KEEP} leaves the directory and says it was kept`, () => {
    const { outcomes, report } = run([OWNER, READER], {
      env: { [KEEP]: "1" },
      onRun: (id) => id === "owner" && plant(defaultDir()),
    });
    expect(existsSync(defaultDir())).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("kept");
    expect(report).toContain(KEEP);
  });

  it.each(["0", "false", "", "no", "2", "off"])("treats %j as not asking to keep it", (value) => {
    run([OWNER], { env: { [KEEP]: value }, onRun: (id) => id === "owner" && plant(defaultDir()) });
    expect(existsSync(defaultDir())).toBe(false);
  });
});

describe("what counts as asking to keep it", () => {
  it.each(["1", "true", "TRUE", "yes", "Yes"])("keeps on %j", (value) => {
    expect(wantsKeep(value)).toBe(true);
  });
  it.each([undefined, "", "0", "false", "no", "2", "keep"])("does not keep on %j", (value) => {
    expect(wantsKeep(value)).toBe(false);
  });
  it("keeps the directory on yes, as --help says", () => {
    run([OWNER], { env: { [KEEP]: "yes" }, onRun: (id) => id === "owner" && plant(defaultDir()) });
    expect(existsSync(defaultDir())).toBe(true);
  });
});

describe("the directory deleted is the one the coverage build used", () => {
  it("follows CARGO_LLVM_COV_TARGET_DIR, relative to the repository, and leaves the default alone", () => {
    const moved = join(root, "elsewhere", "cov");
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: "elsewhere/cov" },
      onRun: () => {
        plant(moved, { "CACHEDIR.TAG": "Signature: 8a477f597d28d172789f06886806bc55\n", "debug/x": "x" });
        plant(defaultDir());
      },
    });
    expect(existsSync(moved)).toBe(false);
    expect(existsSync(defaultDir())).toBe(true);
    expect(firstCleanup(outcomes).dir).toBe(moved);
  });

  it("follows the cargo target directory when it is moved, as CARGO_TARGET_DIR would", () => {
    const moved = join(outside, "shared-target");
    run([OWNER], {
      env: { CARGO_TARGET_DIR: moved },
      cargoMetadata: metadata(moved),
      onRun: () => plant(join(moved, "llvm-cov-target"), { "CACHEDIR.TAG": "x", "debug/x": "x" }),
    });
    expect(existsSync(join(moved, "llvm-cov-target"))).toBe(false);
  });

  it("deletes only the llvm-cov-target subdirectory of the cargo target directory", () => {
    run([OWNER], {
      onRun: () => {
        plant(defaultDir());
        plant(join(root, "src-tauri", "target", "debug"), { "keep.bin": "k" });
      },
    });
    expect(existsSync(join(root, "src-tauri", "target", "debug", "keep.bin"))).toBe(true);
  });

  // cargo-llvm-cov 0.9.1 reads CARGO_LLVM_COV_BUILD_DIR only beside CARGO_LLVM_COV_TARGET_DIR,
  // and uses the build directory only when cargo's build.build-dir is configured (which
  // `cargo metadata` shows as build_directory differing from target_directory).
  const BUILD_ENV = {
    CARGO_LLVM_COV_TARGET_DIR: "tgt/llvm-cov-target",
    CARGO_LLVM_COV_BUILD_DIR: "build-scratch/llvm-cov-target",
  };
  const configuredBuildDir = () => metadata(join(root, "src-tauri", "target"), join(root, "cargo-build"));

  it("follows CARGO_LLVM_COV_BUILD_DIR when cargo's build-dir is configured", () => {
    const build = join(root, "build-scratch", "llvm-cov-target");
    run([OWNER], {
      env: BUILD_ENV,
      cargoMetadata: configuredBuildDir(),
      onRun: () => {
        plant(join(root, "tgt", "llvm-cov-target"));
        plant(build);
      },
    });
    expect(existsSync(build)).toBe(false);
    expect(existsSync(join(root, "tgt", "llvm-cov-target"))).toBe(false);
  });

  // `cargo metadata` cannot tell "build-dir not configured" from "configured to the target's own path",
  // so with both variables set and no difference in metadata, the build directory is optional: it goes
  // only if this run wrote it, and a stale one is left alone without a warning.
  it("leaves a stale CARGO_LLVM_COV_BUILD_DIR alone when cargo shows no separate build-dir, without a warning", () => {
    const build = join(root, "build-scratch", "llvm-cov-target");
    plant(build, { "stale.bin": "old" });
    const { outcomes, report } = run([OWNER], {
      env: BUILD_ENV,
      onRun: () => plant(join(root, "tgt", "llvm-cov-target")),
    });
    expect(existsSync(join(root, "tgt", "llvm-cov-target"))).toBe(false);
    expect(existsSync(build)).toBe(true);
    expect(outcomes[0].cleanups?.some(cleanupProblem)).toBe(false);
    expect(report).not.toMatch(/NOT REMOVED/);
  });

  it("removes CARGO_LLVM_COV_BUILD_DIR when this run wrote it even though cargo shows no separate build-dir", () => {
    const build = join(root, "build-scratch", "llvm-cov-target");
    run([OWNER], {
      env: BUILD_ENV,
      onRun: () => {
        plant(join(root, "tgt", "llvm-cov-target"));
        plant(build);
      },
    });
    expect(existsSync(build)).toBe(false);
  });

  it("leaves CARGO_LLVM_COV_BUILD_DIR alone when CARGO_LLVM_COV_TARGET_DIR is not set, as the build never read it", () => {
    const build = join(root, "build-scratch", "llvm-cov-target");
    run([OWNER], {
      env: { CARGO_LLVM_COV_BUILD_DIR: "build-scratch/llvm-cov-target" },
      cargoMetadata: configuredBuildDir(),
      onRun: () => {
        plant(defaultDir());
        plant(build);
      },
    });
    expect(existsSync(defaultDir())).toBe(false);
    expect(existsSync(build)).toBe(true);
  });

  it("does not touch cargo's build directory when CARGO_LLVM_COV_TARGET_DIR moved the build elsewhere", () => {
    const cargoBuild = join(root, "cargo-build", "llvm-cov-target");
    run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: "tgt/llvm-cov-target" },
      cargoMetadata: configuredBuildDir(),
      onRun: () => {
        plant(join(root, "tgt", "llvm-cov-target"));
        plant(cargoBuild);
      },
    });
    expect(existsSync(cargoBuild)).toBe(true);
  });

  it("follows a separate cargo build directory when cargo reports one", () => {
    const buildBase = join(root, "builds");
    run([OWNER], {
      cargoMetadata: metadata(join(root, "src-tauri", "target"), buildBase),
      onRun: () => {
        plant(defaultDir());
        plant(join(buildBase, "llvm-cov-target"));
      },
    });
    expect(existsSync(join(buildBase, "llvm-cov-target"))).toBe(false);
    expect(existsSync(defaultDir())).toBe(false);
  });
});

describe("it refuses rather than delete what it cannot identify, and says so", () => {
  const first = firstCleanup;

  it("does not follow a symlink at the path", () => {
    const precious = join(outside, "precious");
    plant(precious, { "keep.txt": "do not delete" });
    const { outcomes, report } = run([OWNER], {
      onRun: () => {
        mkdirSync(join(root, "src-tauri", "target"), { recursive: true });
        symlinkSync(precious, defaultDir());
      },
    });
    expect(readFileSync(join(precious, "keep.txt"), "utf8")).toBe("do not delete");
    expect(lstatSync(defaultDir()).isSymbolicLink()).toBe(true);
    expect(first(outcomes).status).toBe("refused");
    expect(report).toMatch(/NOT REMOVED/);
    expect(report).toMatch(/symlink/i);
  });

  it("does not delete through a symlinked parent that leads outside the repository", () => {
    const real = join(outside, "real-target");
    plant(join(real, "llvm-cov-target"), { "keep.txt": "do not delete" });
    mkdirSync(join(root, "src-tauri"), { recursive: true });
    symlinkSync(real, join(root, "src-tauri", "target"));
    const { outcomes } = run([OWNER], {
      onRun: () => {},
    });
    expect(readFileSync(join(real, "llvm-cov-target", "keep.txt"), "utf8")).toBe("do not delete");
    expect(first(outcomes).status).toBe("refused");
  });

  it("does not delete a directory that contains the repository, and never locks beside it", () => {
    const parent = join(root, "..");
    const { outcomes } = run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: parent } });
    expect(existsSync(root)).toBe(true);
    expect(first(outcomes).status).toBe("refused");
    expect(first(outcomes).detail).toMatch(/contains, the repository/);
  });

  it("does not delete the repository root itself", () => {
    plant(root, { "CACHEDIR.TAG": "x", "src/keep.txt": "keep" });
    const { outcomes } = run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: "." } });
    expect(existsSync(join(root, "src", "keep.txt"))).toBe(true);
    expect(first(outcomes).status).toBe("refused");
    expect(first(outcomes).detail).toMatch(/contains, the repository/);
    expect(existsSync(`${root}.ci-local.lock`)).toBe(false);
  });

  it("does not delete the home directory", () => {
    const home = join(outside, "home");
    plant(home, { "CACHEDIR.TAG": "x", "doc.txt": "mine" });
    const { outcomes } = run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: home } });
    expect(readFileSync(join(home, "doc.txt"), "utf8")).toBe("mine");
    expect(first(outcomes).status).toBe("refused");
  });

  it("refuses the real home directory before any delete is attempted", () => {
    // The production delete path with the real $HOME, so `remove` is a stub that fails the test: a
    // regression here must never be able to delete the home directory.
    const removed: string[] = [];
    const outcomes = runGates([OWNER], {
      platform: "darwin",
      root,
      log: () => {},
      scratch: {
        env: { CARGO_LLVM_COV_TARGET_DIR: homedir() },
        cargoMetadata: metadata(),
        listProcesses: () => "",
        processStart,
        remove: (dir) => {
          removed.push(dir);
          throw new Error(`refusing to let a test delete ${dir}`);
        },
      },
      run: () => ok,
    });
    expect(removed).toEqual([]);
    expect(first(outcomes).status).toBe("refused");
    expect(existsSync(homedir())).toBe(true);
  });

  it("does not delete outside the repository when only a config file moved the target", () => {
    const moved = join(outside, "config-target");
    plant(join(moved, "llvm-cov-target"), { "keep.txt": "do not delete" });
    const { outcomes, report } = run([OWNER], { cargoMetadata: metadata(moved) });
    expect(readFileSync(join(moved, "llvm-cov-target", "keep.txt"), "utf8")).toBe("do not delete");
    expect(first(outcomes).status).toBe("refused");
    expect(report).toMatch(/outside the repository/i);
  });

  it("does not delete a differently named CARGO_LLVM_COV_TARGET_DIR that is not a cargo target directory", () => {
    const named = join(outside, "documents");
    plant(named, { "report.txt": "mine" });
    const { outcomes } = run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: named } });
    expect(readFileSync(join(named, "report.txt"), "utf8")).toBe("mine");
    expect(first(outcomes).status).toBe("refused");
  });

  it("does not delete the regular cargo target directory even when named explicitly", () => {
    const regular = join(root, "src-tauri", "target");
    plant(regular, { "CACHEDIR.TAG": "x", "debug/keep.bin": "k" });
    const { outcomes } = run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: regular } });
    expect(existsSync(join(regular, "debug", "keep.bin"))).toBe(true);
    expect(first(outcomes).status).toBe("refused");
  });

  // cargo-llvm-cov v0.9.1 src/env.rs `var()` returns None for an empty value: empty is unset.
  it("reads an empty CARGO_LLVM_COV_TARGET_DIR as unset, as cargo-llvm-cov does, and cleans the default", () => {
    run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: "" }, onRun: (id) => id === "owner" && plant(defaultDir()) });
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("reads an empty CARGO_LLVM_COV_BUILD_DIR as unset beside a named target directory", () => {
    const named = join(root, "tgt", "llvm-cov-target");
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: "tgt/llvm-cov-target", CARGO_LLVM_COV_BUILD_DIR: "" },
      onRun: (id) => id === "owner" && plant(named),
    });
    expect(existsSync(named)).toBe(false);
    expect(first(outcomes).status).toBe("removed");
  });

  it("deletes nothing and fails loudly when the location cannot be resolved", () => {
    plant(defaultDir());
    const { outcomes, report } = run([OWNER], {
      cargoMetadata: () => {
        throw new Error("cargo metadata timed out");
      },
    });
    expect(existsSync(defaultDir())).toBe(true);
    expect(first(outcomes).status).toBe("failed");
    expect(report).toMatch(/NOT REMOVED/);
    expect(report).toContain("cargo metadata timed out");
  });

  it("reports a failed removal as failed, never as removed", () => {
    const lines: string[] = [];
    const outcomes = runGates([OWNER], {
      platform: "darwin",
      root,
      log: (l) => lines.push(l),
      scratch: {
        ...scratchOptions(),
        remove: () => {
          throw new Error("EBUSY");
        },
      },
      run: () => {
        plant(defaultDir());
        return ok;
      },
    });
    expect(first(outcomes).status).toBe("failed");
    expect(summarize(outcomes)).toMatch(/NOT REMOVED/);
    expect(summarize(outcomes)).not.toMatch(/\bremoved\b.*llvm-cov-target/);
  });

  it("does not let a refused cleanup turn a passing gate into a failing one", () => {
    const { outcomes } = run([OWNER], { cargoMetadata: metadata(join(outside, "t")) });
    expect(outcomes[0].status).toBe("passed");
  });
});

describe("a path with .. in it is not guessed at", () => {
  // cargo-llvm-cov joins the raw string and the OS resolves `..` through symlinks; path.resolve would
  // collapse it as text and name a different directory.
  const setup = () => {
    const deep = join(outside, "elsewhere", "deep");
    mkdirSync(deep, { recursive: true });
    symlinkSync(deep, join(root, "link"));
    const lexical = join(root, "llvm-cov-target");
    const physical = join(outside, "elsewhere", "llvm-cov-target");
    plant(lexical, { "unrelated.txt": "not this build" });
    plant(physical, { "CACHEDIR.TAG": "x", "real-build.bin": "x" });
    return { lexical, physical };
  };

  it("refuses CARGO_LLVM_COV_TARGET_DIR=link/../llvm-cov-target and deletes neither directory", () => {
    const { lexical, physical } = setup();
    const { outcomes, report } = run([OWNER], { env: { CARGO_LLVM_COV_TARGET_DIR: "link/../llvm-cov-target" } });
    expect(readFileSync(join(lexical, "unrelated.txt"), "utf8")).toBe("not this build");
    expect(existsSync(join(physical, "real-build.bin"))).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(report).toMatch(/NOT REMOVED/);
    expect(report).toContain('".." component');
  });

  it("refuses a CARGO_LLVM_COV_BUILD_DIR with .. in it as well", () => {
    const { lexical } = setup();
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: "tgt/llvm-cov-target", CARGO_LLVM_COV_BUILD_DIR: "link/../llvm-cov-target" },
      cargoMetadata: metadata(join(root, "src-tauri", "target"), join(root, "cargo-build")),
      onRun: () => plant(join(root, "tgt", "llvm-cov-target")),
    });
    expect(readFileSync(join(lexical, "unrelated.txt"), "utf8")).toBe("not this build");
    expect(firstCleanup(outcomes).status).toBe("refused");
  });

  it("refuses a CARGO_TARGET_DIR with .. in it rather than trust where it leads", () => {
    const { physical } = setup();
    const moved = join(outside, "shared");
    plant(join(moved, "llvm-cov-target"), { "CACHEDIR.TAG": "x" });
    const { outcomes } = run([OWNER], {
      env: { CARGO_TARGET_DIR: `${outside}/shared/../shared` },
      cargoMetadata: metadata(moved),
      onRun: () => writeFileSync(join(moved, "llvm-cov-target", "new.bin"), "n"),
    });
    expect(existsSync(join(moved, "llvm-cov-target", "new.bin"))).toBe(true);
    expect(existsSync(join(physical, "real-build.bin"))).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
  });
});

describe("outside the repository a regular cargo target is never deleted, whatever names it", () => {
  it("refuses a sibling worktree's target that merely holds CACHEDIR.TAG", () => {
    const sibling = join(outside, "sibling", "src-tauri", "target");
    plant(sibling, { "CACHEDIR.TAG": "x", "debug/.fingerprint/a": "a", "debug/gitpulse": "regular build" });
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: sibling },
      onRun: () => writeFileSync(join(sibling, "touched-by-this-run"), "t"),
    });
    expect(existsSync(join(sibling, "debug", "gitpulse"))).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
  });

  it("refuses an outside directory not named llvm-cov-target even with markers and no profile directories", () => {
    const named = join(outside, "cov");
    plant(named, { "CACHEDIR.TAG": "x", "x.bin": "x" });
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: named },
      onRun: () => writeFileSync(join(named, "y.bin"), "y"),
    });
    expect(existsSync(join(named, "x.bin"))).toBe(true);
    expect(firstCleanup(outcomes).detail).toMatch(/named llvm-cov-target/);
  });

  it("refuses an outside llvm-cov-target that holds no cargo marker", () => {
    const named = join(outside, "llvm-cov-target");
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: named },
      onRun: () => plant(named, { "x.bin": "x" }),
    });
    expect(existsSync(join(named, "x.bin"))).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
  });

  it("refuses an in-repository directory that looks like a regular cargo target", () => {
    const named = join(root, "build", "cov");
    const { outcomes } = run([OWNER], {
      env: { CARGO_LLVM_COV_TARGET_DIR: "build/cov" },
      onRun: () => plant(named, { "CACHEDIR.TAG": "x", "debug/.fingerprint/a": "a" }),
    });
    expect(existsSync(join(named, "debug", ".fingerprint", "a"))).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
  });
});

describe("only a build this run wrote is deleted", () => {
  const shared = () => join(outside, "shared-target");
  const sharedBuild = () => join(shared(), "llvm-cov-target");
  const sharedOptions = (extra: { results?: Record<string, typeof ok>; onRun?: (id: string) => void } = {}) => ({
    env: { CARGO_TARGET_DIR: shared() },
    cargoMetadata: metadata(shared()),
    ...extra,
  });
  const marked = { "CACHEDIR.TAG": "x", "debug/x.rlib": "x" };

  it("leaves a directory that predates the run and did not change, and says why", () => {
    plant(defaultDir());
    const { outcomes, report } = run([OWNER]);
    expect(existsSync(defaultDir())).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(report).toMatch(/predates this run/);
    expect(report).toMatch(/NOT REMOVED/);
  });

  it("deletes a directory that predates the run when the run changed it", () => {
    plant(defaultDir());
    backdate(defaultDir());
    run([OWNER], { onRun: (id) => id === "owner" && writeFileSync(join(defaultDir(), "debug", "new.profraw"), "n") });
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("leaves another run's live shared directory when this gate never ran cargo (slot gate exit 75)", () => {
    plant(sharedBuild(), marked);
    const { outcomes, report } = run(
      [OWNER],
      sharedOptions({
        results: { owner: noSlot },
        // Another run is writing it while this one waits for a slot.
        onRun: () => writeFileSync(join(sharedBuild(), "other-run.profraw"), "o"),
      }),
    );
    expect(existsSync(join(sharedBuild(), "other-run.profraw"))).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(report).toMatch(/did not run cargo to completion/);
  });

  it("still cleans up after a gate that ran cargo and failed its tests", () => {
    run([OWNER], { results: { owner: bad }, onRun: (id) => id === "owner" && plant(defaultDir()) });
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("does not clean up after a gate that threw before it could say whether cargo ran", () => {
    expect(() =>
      run([OWNER], {
        onRun: (id) => {
          plant(defaultDir());
          if (id === "owner") throw new Error("runner blew up");
        },
      }),
    ).toThrow("runner blew up");
    expect(existsSync(defaultDir())).toBe(true);
  });

  it("deletes a shared directory this run created, when nothing live names it", () => {
    const { outcomes } = run([OWNER], sharedOptions({ onRun: (id) => id === "owner" && plant(sharedBuild(), marked) }));
    expect(existsSync(sharedBuild())).toBe(false);
    expect(firstCleanup(outcomes).status).toBe("removed");
  });
});

describe("a shared directory is not deleted while anything may be using it", () => {
  const shared = () => join(outside, "shared-target");
  const build = () => join(shared(), "llvm-cov-target");
  const runShared = (listProcesses: () => string, remove?: (dir: string) => void) =>
    runGates([OWNER], {
      platform: "darwin",
      root,
      log: () => {},
      scratch: {
        env: { CARGO_TARGET_DIR: shared() },
        cargoMetadata: metadata(shared()),
        home: join(outside, "home"),
        listProcesses,
        processStart,
        remove: remove ?? guardedRemove,
      },
      run: () => {
        plant(build(), { "CACHEDIR.TAG": "x", "debug/x.rlib": "x" });
        return ok;
      },
    });

  it("refuses when a process names the directory in its arguments", () => {
    const outcomes = runShared(() => ` 123 /usr/bin/llvm-cov report --object ${build()}/debug/x\n 456 node other\n`);
    expect(existsSync(build())).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(firstCleanup(outcomes).detail).toMatch(/live process/);
  });

  it("refuses when a process runs an executable from inside it", () => {
    const outcomes = runShared(() => ` 99 ${build()}/debug/deps/waylode_lib-abc --nocapture\n`);
    expect(existsSync(build())).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
  });

  it("is not fooled into refusing by a longer sibling name, and ignores itself", () => {
    const outcomes = runShared(() => ` 7 tail ${build()}2/log\n ${process.pid} node ${build()}\n`);
    expect(firstCleanup(outcomes).status).toBe("removed");
  });

  it("refuses when ps cannot be read, since that is not proof it is unused", () => {
    const outcomes = runShared(() => {
      throw new Error("ps exited 1");
    });
    expect(existsSync(build())).toBe(true);
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(firstCleanup(outcomes).detail).toMatch(/could not be shown to be unused/);
  });

  it("refuses if the directory is swapped for another between the checks and the delete", () => {
    const removed: string[] = [];
    const outcomes = runShared(
      () => {
        // The last thing before the delete: another run replaces the directory.
        renameSync(build(), `${build()}.old`);
        plant(build(), { "CACHEDIR.TAG": "x", "other-runs.bin": "live" });
        return "";
      },
      (dir) => removed.push(dir),
    );
    expect(removed).toEqual([]);
    expect(existsSync(join(build(), "other-runs.bin"))).toBe(true);
    expect(firstCleanup(outcomes).detail).toMatch(/changed identity/);
  });
});

describe("no test can reach a real delete outside its own temp directories", () => {
  it("makes the default delete throw for the home directory and for the temp roots themselves", () => {
    const options = scratchOptions();
    expect(options.remove).toBe(guardedRemove);
    expect(() => guardedRemove(homedir())).toThrow(/test guard/);
    expect(() => guardedRemove(root)).toThrow(/test guard/);
    expect(() => guardedRemove(tmpdir())).toThrow(/test guard/);
  });
});

describe("a run lock keeps two ci:local runs from deleting each other's build", () => {
  const lockFile = () => join(root, "src-tauri", "target", "llvm-cov-target.ci-local.lock");
  const writeLock = (file: string, body: object) => {
    mkdirSync(join(file, ".."), { recursive: true });
    writeFileSync(file, JSON.stringify(body));
  };

  it("is taken before the gate runs, records pid, start and directory, and is gone after a clean run", () => {
    const during: { pid: number; start: string; dir: string }[] = [];
    run([OWNER, READER], {
      onRun: (id) => {
        if (id !== "owner") return;
        during.push(JSON.parse(readFileSync(lockFile(), "utf8")));
        plant(defaultDir());
      },
    });
    expect(during).toHaveLength(1);
    expect(during[0]).toMatchObject({ pid: process.pid, start: "this-run-started", dir: defaultDir() });
    expect(existsSync(lockFile())).toBe(false);
    expect(existsSync(defaultDir())).toBe(false);
  });

  it("is held through the gates that read the report, until the cleanup point", () => {
    const seen: Record<string, boolean> = {};
    run([OWNER, OTHER, READER], { onRun: (id) => (seen[id] = existsSync(lockFile())) });
    expect(seen).toEqual({ owner: true, other: true, reader: true });
    expect(existsSync(lockFile())).toBe(false);
  });

  it("is removed after a gate failure", () => {
    run([OWNER, READER], { results: { owner: bad }, onRun: (id) => id === "owner" && plant(defaultDir()) });
    expect(existsSync(lockFile())).toBe(false);
  });

  it("is removed when a later gate throws", () => {
    expect(() =>
      run([OWNER, gate("boom")], {
        onRun: (id) => {
          if (id === "boom") throw new Error("runner blew up");
        },
      }),
    ).toThrow("runner blew up");
    expect(existsSync(lockFile())).toBe(false);
  });

  it("is removed when the owning gate's own runner throws", () => {
    expect(() =>
      run([OWNER], {
        onRun: () => {
          throw new Error("runner blew up");
        },
      }),
    ).toThrow("runner blew up");
    expect(existsSync(lockFile())).toBe(false);
  });

  it("is removed when the build is kept on request", () => {
    run([OWNER], { env: { [KEEP]: "1" }, onRun: () => plant(defaultDir()) });
    expect(existsSync(lockFile())).toBe(false);
    expect(existsSync(defaultDir())).toBe(true);
  });

  it("makes a second run sharing the directory refuse while the first is live, without taking the lock over", () => {
    let nested: Outcome[] = [];
    let depth = 0;
    run([OWNER], {
      onRun: (id) => {
        if (id !== "owner" || depth > 0) return;
        depth += 1;
        plant(defaultDir());
        // The other run: same directory, and it writes to it while the first run's lock is live.
        nested = run([OWNER], { onRun: (inner) => inner === "owner" && writeFileSync(join(defaultDir(), "debug", "theirs.bin"), "t") }).outcomes;
        expect(existsSync(lockFile())).toBe(true);
        expect(existsSync(join(defaultDir(), "debug", "theirs.bin"))).toBe(true);
      },
    });
    expect(firstCleanup(nested).status).toBe("refused");
    expect(firstCleanup(nested).detail).toBe(`another ci:local run (pid ${process.pid}) is using it`);
    // The first run, which holds the lock, cleans up as normal.
    expect(existsSync(defaultDir())).toBe(false);
    expect(existsSync(lockFile())).toBe(false);
  });

  it("refuses a directory whose lock belongs to a live process, and leaves that lock as it was", () => {
    liveProcesses.set(4242, "Sun Nov 15 10:00:00 2026");
    const held = { pid: 4242, start: "Sun Nov 15 10:00:00 2026", dir: defaultDir(), token: "theirs" };
    writeLock(lockFile(), held);
    const { outcomes, report } = run([OWNER], { onRun: () => plant(defaultDir()) });
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(report).toContain("another ci:local run (pid 4242) is using it");
    expect(existsSync(defaultDir())).toBe(true);
    expect(JSON.parse(readFileSync(lockFile(), "utf8"))).toEqual(held);
  });

  it("replaces a lock whose process is gone, says so, and deletes", () => {
    writeLock(lockFile(), { pid: 424242, start: "gone", dir: defaultDir(), token: "old" });
    const { outcomes, report } = run([OWNER], { onRun: () => plant(defaultDir()) });
    expect(firstCleanup(outcomes).status).toBe("removed");
    expect(report).toContain("replaced a stale run lock left by pid 424242");
    expect(existsSync(defaultDir())).toBe(false);
    expect(existsSync(lockFile())).toBe(false);
  });

  it("treats a lock whose pid now belongs to a different process as stale", () => {
    liveProcesses.set(4242, "Sun Nov 15 12:00:00 2026"); // a later process reused the pid
    writeLock(lockFile(), { pid: 4242, start: "Sun Nov 15 10:00:00 2026", dir: defaultDir(), token: "old" });
    const { outcomes, report } = run([OWNER], { onRun: () => plant(defaultDir()) });
    expect(firstCleanup(outcomes).status).toBe("removed");
    expect(report).toContain("replaced a stale run lock left by pid 4242");
  });

  it("refuses rather than guess when the lock file cannot be read", () => {
    mkdirSync(join(lockFile(), ".."), { recursive: true });
    writeFileSync(lockFile(), "not json");
    const { outcomes } = run([OWNER], { onRun: () => plant(defaultDir()) });
    expect(firstCleanup(outcomes).status).toBe("refused");
    expect(firstCleanup(outcomes).detail).toMatch(/unreadable lock/);
    expect(existsSync(defaultDir())).toBe(true);
    expect(readFileSync(lockFile(), "utf8")).toBe("not json");
  });

  // POSIX-only: a read-only directory is how this makes the lock unwritable; chmod does not do that on Windows.
  it.skipIf(process.getuid?.() === 0 || process.platform === "win32")("reports a lock that cannot be created as a refusal, never as removed", () => {
    const parent = join(root, "src-tauri", "target");
    plant(defaultDir());
    chmodSync(parent, 0o555);
    try {
      const { outcomes, report } = run([OWNER], { onRun: () => writeFileSync(join(defaultDir(), "debug", "new.bin"), "n") });
      expect(firstCleanup(outcomes).status).toBe("refused");
      expect(firstCleanup(outcomes).detail).toMatch(/could not take the run lock/);
      expect(report).toMatch(/NOT REMOVED/);
      expect(existsSync(defaultDir())).toBe(true);
    } finally {
      chmodSync(parent, 0o755);
    }
  });

  it("applies outside the repository too, beside the shared directory", () => {
    const shared = join(outside, "shared-target");
    const sharedLock = join(shared, "llvm-cov-target.ci-local.lock");
    liveProcesses.set(4242, "up");
    writeLock(sharedLock, { pid: 4242, start: "up", dir: join(shared, "llvm-cov-target"), token: "theirs" });
    const { outcomes } = run([OWNER], {
      env: { CARGO_TARGET_DIR: shared },
      cargoMetadata: metadata(shared),
      onRun: () => plant(join(shared, "llvm-cov-target"), { "CACHEDIR.TAG": "x", "debug/x": "x" }),
    });
    expect(firstCleanup(outcomes).detail).toMatch(/pid 4242/);
    expect(existsSync(join(shared, "llvm-cov-target", "debug", "x"))).toBe(true);
    expect(existsSync(sharedLock)).toBe(true);
  });
});

describe("the live-process check matches every spelling of the path, on path boundaries", () => {
  const build = () => defaultDir();
  const alias = () => (build().startsWith("/private/") ? build().slice("/private".length) : `/private${build()}`);
  const withListing = (listing: string) => {
    const outcomes = runGates([OWNER], {
      platform: "darwin",
      root,
      log: () => {},
      scratch: { ...scratchOptions(), listProcesses: () => listing },
      run: () => {
        plant(build());
        return ok;
      },
    });
    return firstCleanup(outcomes);
  };

  it("sees a process inside the repository, where there used to be no check at all", () => {
    expect(withListing(` 77 cargo llvm-cov --target-dir ${build()}\n`).status).toBe("refused");
    expect(existsSync(build())).toBe(true);
  });

  // macOS-only: `/private` is the prefix macOS puts on /tmp, /var and /etc.
  it.skipIf(process.platform !== "darwin")("sees the /private spelling of the same path", () => {
    expect(withListing(` 77 ${alias()}/debug/deps/waylode_lib --nocapture\n`).status).toBe("refused");
  });

  it("sees the path inside --target-dir=...", () => {
    expect(withListing(` 77 cargo test --target-dir=${build()}\n`).status).toBe("refused");
  });

  it("does not match a longer directory that merely contains the path after another prefix", () => {
    expect(withListing(` 77 cp /other${build()}/a /somewhere\n`).status).toBe("removed");
  });

  it("does not match a sibling whose name starts with it", () => {
    expect(withListing(` 77 tail ${build()}-2/log\n`).status).toBe("removed");
  });
});

describe("a passing gate whose build cannot be found is a warning, not a quiet success", () => {
  it("reports not-found with the prominence of a refusal, and in the NOT REMOVED line", () => {
    const { outcomes, report } = run([OWNER]);
    const done = firstCleanup(outcomes);
    expect(done.status).toBe("not-found");
    expect(cleanupProblem(done)).toBe(true);
    expect(report).toMatch(/COVERAGE BUILD NOT REMOVED \(not-found\)/);
    expect(report).toMatch(/1 scratch directory NOT REMOVED/);
  });

  it("logs it with the warning marker while the run is going", () => {
    const { lines } = run([OWNER]);
    expect(lines.join("\n")).toMatch(/! COVERAGE BUILD NOT REMOVED \(not-found\)/);
  });

  it("is quiet when the gate did not pass and so may have built nothing", () => {
    const { outcomes } = run([OWNER], { results: { owner: noSlot } });
    expect(firstCleanup(outcomes).status).toBe("absent");
    expect(cleanupProblem(firstCleanup(outcomes))).toBe(false);
  });
});

describe("the exit code when the gates passed but the disk was not cleaned", () => {
  const mainWith = (env: Record<string, string>, results: Record<string, typeof ok> = {}, onRun?: (id: string) => void) =>
    main([], {
      gates: [OWNER, READER],
      root,
      log: () => {},
      scratch: scratchOptions(env),
      run: (g) => {
        onRun?.(g.id);
        return results[g.id] ?? ok;
      },
    });

  it("is EXIT_SCRATCH_NOT_REMOVED (4) when a coverage build was refused, failed or not found", () => {
    expect(mainWith({})).toBe(EXIT_SCRATCH_NOT_REMOVED); // owner passed, nothing found
    expect(mainWith({ CARGO_LLVM_COV_TARGET_DIR: homedir() })).toBe(EXIT_SCRATCH_NOT_REMOVED); // refused
  });

  it("is 0 when the build was removed", () => {
    expect(mainWith({}, {}, (id) => id === "owner" && plant(defaultDir()))).toBe(0);
  });

  it("is 0 when the build was kept on request", () => {
    expect(mainWith({ [KEEP]: "1" }, {}, (id) => id === "owner" && plant(defaultDir()))).toBe(0);
  });

  it("stays 1 when a gate failed, whatever happened to the build", () => {
    expect(mainWith({}, { reader: bad })).toBe(1);
  });

  it("is documented in --help", () => {
    const lines: string[] = [];
    const original = console.log;
    console.log = (line: string) => lines.push(line);
    try {
      main(["--help"]);
    } finally {
      console.log = original;
    }
    expect(lines.join("\n")).toMatch(/4 every gate passed but the coverage build was not removed/);
    expect(lines.join("\n")).toContain("1 (or true, yes)");
  });
});

describe("exit code precedence: a failed gate, then --strict-tree, then a stuck scratch directory", () => {
  const A = "a".repeat(40);
  const B = "b".repeat(40);
  const stable = () => ({ ok: true as const, id: A });
  let reads = 0;
  const moved = () => ({ ok: true as const, id: reads++ === 0 ? A : B });
  // OWNER passes and its coverage build cannot be found: a stuck cleanup.
  const mainWith = (argv: string[], readTree: () => { ok: true; id: string }, results: Record<string, typeof ok> = {}) => {
    reads = 0;
    return main(argv, {
      gates: [OWNER, READER],
      root,
      log: () => {},
      scratch: scratchOptions({}),
      readTree,
      run: (g) => results[g.id] ?? ok,
    });
  };

  it("keeps the published meanings: 3 is the tree, 4 is the scratch directory", () => {
    expect(EXIT_TREE_UNSTABLE).toBe(3);
    expect(EXIT_SCRATCH_NOT_REMOVED).toBe(4);
  });

  it("passing gates plus a stuck cleanup, without --strict-tree, is 4 whatever the tree did", () => {
    expect(mainWith([], stable)).toBe(EXIT_SCRATCH_NOT_REMOVED);
    expect(mainWith([], moved)).toBe(EXIT_SCRATCH_NOT_REMOVED);
  });

  it("--strict-tree with a stable tree and a stuck cleanup is 4", () => {
    expect(mainWith(["--strict-tree"], stable)).toBe(EXIT_SCRATCH_NOT_REMOVED);
  });

  it("a strict-tree violation plus a stuck cleanup is 3", () => {
    expect(mainWith(["--strict-tree"], moved)).toBe(EXIT_TREE_UNSTABLE);
  });

  it("a failed gate beats both: 1", () => {
    expect(mainWith(["--strict-tree"], moved, { reader: bad })).toBe(1);
    expect(mainWith([], stable, { reader: bad })).toBe(1);
  });

  it("Tested-tree stays the last line, and the exit code is 4, when only a cleanup is stuck", () => {
    const lines: string[] = [];
    const code = execute({
      platform: "darwin",
      root,
      scratch: scratchOptions({}),
      readTree: stable,
      log: (line) => lines.push(line),
      run: () => ok,
    });
    expect(code).toBe(EXIT_SCRATCH_NOT_REMOVED);
    const text = lines.join("\n");
    expect(text).toContain("NOT REMOVED");
    expect(lines.at(-1)).toBe(`Tested-tree: ${A}`);
  });

  it("states the precedence in --help and in the header", () => {
    const lines: string[] = [];
    const original = console.log;
    console.log = (line: string) => lines.push(line);
    try {
      main(["--help"]);
    } finally {
      console.log = original;
    }
    expect(lines.join("\n")).toMatch(/1 wins over 3, and 3 over 4/);
    const header = readFileSync(new URL("./ci-local.mjs", import.meta.url), "utf8").split("*/")[0];
    expect(header).toMatch(/order is 1, then 3, then 4/);
  });
});

describe("the declaration on the real gate list", () => {
  it("declares the coverage build as the test gate's scratch, and the floor as its reader", () => {
    const owner = GATES.find((g) => g.id === "cargo-tests");
    const floor = GATES.find((g) => g.id === "coverage-floor");
    expect(owner?.scratch).toEqual([{ kind: "cargo-llvm-cov", manifest: MANIFEST }]);
    expect(floor?.reads).toEqual(expect.arrayContaining(["lcov.info", "coverage/lcov.info"]));
  });

  it("only reads what an earlier gate produces", () => {
    const seen = new Set<string>();
    for (const g of GATES) {
      for (const read of g.reads ?? []) expect(seen.has(read)).toBe(true);
      for (const made of g.produces ?? []) seen.add(made);
    }
  });

  it("keeps the build through the coverage floor and removes it before the run ends", () => {
    const order = GATES.map((g) => g.id);
    const seen: Record<string, boolean> = {};
    runGates(GATES, {
      platform: "darwin",
      root,
      log: () => {},
      scratch: scratchOptions(),
      run: (g) => {
        if (g.id === "cargo-tests") plant(defaultDir());
        seen[g.id] = existsSync(defaultDir());
        return ok;
      },
    });
    const owner = order.indexOf("cargo-tests");
    const floor = order.indexOf("coverage-floor");
    for (const id of order.slice(owner, floor + 1)) expect(seen[id]).toBe(true);
    expect(existsSync(defaultDir())).toBe(false);
  });
});

describe("the wiring main uses, and the cargo query behind it", () => {
  const answer = (stdout: string, status: number | null = 0, error?: Error) => () => ({ stdout, status, error });

  it("reads target and build directories from cargo metadata", () => {
    const got = cargoMetadata(MANIFEST, answer(JSON.stringify({ target_directory: "/t", build_directory: "/b" })));
    expect(got).toEqual({ targetDirectory: "/t", buildDirectory: "/b" });
  });

  it("takes the build directory to be the target directory when cargo does not report one", () => {
    expect(cargoMetadata(MANIFEST, answer(JSON.stringify({ target_directory: "/t" })))).toEqual({
      targetDirectory: "/t",
      buildDirectory: "/t",
    });
  });

  it("asks cargo for metadata only, never to build, over the given manifest", () => {
    const seen: string[][] = [];
    cargoMetadata(MANIFEST, (args) => {
      seen.push(args);
      return { stdout: JSON.stringify({ target_directory: "/t" }), status: 0 };
    });
    expect(seen).toEqual([["metadata", "--no-deps", "--format-version", "1", "--manifest-path", MANIFEST]]);
  });

  it.each([
    ["a timeout or spawn error", answer("", null, new Error("ETIMEDOUT"))],
    ["a non-zero exit", answer("", 101)],
    ["output that is not JSON", answer("not json")],
    ["JSON without a target_directory", answer("{}")],
    ["JSON that is not an object", answer("null")],
  ])("fails, rather than guess a directory, on %s", (_label, runner) => {
    expect(() => cargoMetadata(MANIFEST, runner)).toThrow();
  });

  it("hands main the real environment and cargo query, not a stand-in", () => {
    const context = productionScratchContext();
    expect(context.env).toBe(process.env);
    expect(context.cargoMetadata).toBe(cargoMetadata);
    expect(context.home).toBe(homedir());
  });

  it("main cleans up through the scratch context it is given, and reports it", () => {
    const lines: string[] = [];
    const code = main([], {
      gates: [OWNER, READER],
      root,
      log: (line) => lines.push(line),
      scratch: scratchOptions(),
      run: (g) => {
        if (g.id === "owner") plant(defaultDir());
        return ok;
      },
    });
    expect(code).toBe(0);
    expect(existsSync(defaultDir())).toBe(false);
    expect(lines.join("\n")).toMatch(/removed .*llvm-cov-target/);
  });

  it("main keeps the build when asked to, and still exits on the gates alone", () => {
    const lines: string[] = [];
    const code = main([], {
      gates: [OWNER, READER],
      root,
      log: (line) => lines.push(line),
      scratch: scratchOptions({ [KEEP]: "1" }),
      run: (g) => {
        if (g.id === "owner") plant(defaultDir());
        return g.id === "reader" ? bad : ok;
      },
    });
    expect(code).toBe(1);
    expect(existsSync(defaultDir())).toBe(true);
  });

  it("documents the opt-out in --help", () => {
    const lines: string[] = [];
    const original = console.log;
    console.log = (line: string) => lines.push(line);
    try {
      expect(main(["--help"])).toBe(0);
    } finally {
      console.log = original;
    }
    expect(lines.join("\n")).toContain(KEEP);
  });
});

/**
 * Real throwaway repositories, with Git isolated from this machine's config and
 * from any GIT_* variables the test runner inherited (a hook would set GIT_DIR).
 */
const sandboxes: string[] = [];
afterEach(() => {
  for (const dir of sandboxes.splice(0)) rmSync(dir, { recursive: true, force: true });
});
const sandbox = () => {
  const dir = mkdtempSync(join(tmpdir(), "ci-local-tree-test-"));
  sandboxes.push(dir);
  return dir;
};
// Node's `devNull` on Windows is a `\\.\nul` path, which Git for Windows rejects ("unable to
// access"); Git maps `/dev/null` to the null device on every platform.
const GIT_NULL_CONFIG = "/dev/null";
const isolatedEnv = (): NodeJS.ProcessEnv => {
  const env: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (!key.startsWith("GIT_")) env[key] = value;
  }
  return { ...env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: GIT_NULL_CONFIG };
};
const git = (cwd: string, ...args: string[]): string => {
  const result = spawnSync(
    "git",
    ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", ...args],
    { cwd, env: isolatedEnv(), encoding: "utf8" },
  );
  if (result.status !== 0) throw new Error(`git ${args.join(" ")}: ${result.stderr}`);
  return result.stdout;
};
const makeRepo = () => {
  const repo = join(sandbox(), "repo");
  mkdirSync(repo);
  git(repo, "init", "-q");
  writeFileSync(join(repo, "tracked.txt"), "one\n");
  writeFileSync(join(repo, ".gitignore"), "ignored.log\n");
  git(repo, "add", "tracked.txt", ".gitignore");
  git(repo, "commit", "-q", "-m", "first");
  return repo;
};
const readTree = (repo: string, extra: { tmpRoot?: string; run?: never } = {}) =>
  workingTreeId(repo, { env: isolatedEnv(), ...extra });
const idOf = (repo: string): string => {
  const reading = readTree(repo);
  if (!reading.ok) throw new Error(reading.reason);
  return reading.id;
};

// Each case spawns git about nine times (three to build the repository, three per
// reading). A Windows runner spawns git far slower than macOS or Linux, and under the
// full suite one case passed 5 s (Frontend (windows-latest), 15be00ece), so the cases
// get the time this file's other git-spawning contracts get.
describe("workingTreeId reads the tree that is on disk", { timeout: 30_000 }, () => {
  it("is the same on two calls when nothing changed", () => {
    const repo = makeRepo();
    expect(idOf(repo)).toBe(idOf(repo));
    expect(idOf(repo)).toMatch(/^[0-9a-f]{40,64}$/);
  });

  it("equals HEAD's tree on a clean checkout", () => {
    const repo = makeRepo();
    expect(idOf(repo)).toBe(git(repo, "rev-parse", "HEAD^{tree}").trim());
  });

  it("changes when a tracked file is edited", () => {
    const repo = makeRepo();
    const before = idOf(repo);
    writeFileSync(join(repo, "tracked.txt"), "two\n");
    expect(idOf(repo)).not.toBe(before);
  });

  it("changes when an untracked file appears", () => {
    const repo = makeRepo();
    const before = idOf(repo);
    writeFileSync(join(repo, "new.txt"), "x\n");
    expect(idOf(repo)).not.toBe(before);
  });

  it("does not change when only an ignored file appears", () => {
    const repo = makeRepo();
    const before = idOf(repo);
    writeFileSync(join(repo, "ignored.log"), "noise\n");
    expect(idOf(repo)).toBe(before);
  });

  it("works with no index to copy, building one from the files", () => {
    const repo = join(sandbox(), "fresh");
    mkdirSync(repo);
    git(repo, "init", "-q");
    writeFileSync(join(repo, "a.txt"), "a\n");
    expect(existsSync(join(repo, ".git", "index"))).toBe(false);
    const first = idOf(repo);
    expect(first).toMatch(/^[0-9a-f]{40,64}$/);
    expect(existsSync(join(repo, ".git", "index"))).toBe(false);
    writeFileSync(join(repo, "a.txt"), "b\n");
    expect(idOf(repo)).not.toBe(first);
  });

  it("leaves the real index and git status exactly as they were", () => {
    const repo = makeRepo();
    writeFileSync(join(repo, "tracked.txt"), "edited\n");
    writeFileSync(join(repo, "new.txt"), "x\n");
    git(repo, "add", "new.txt");
    writeFileSync(join(repo, "untracked.txt"), "u\n");
    const status = () => git(repo, "status", "--porcelain=v2", "--untracked-files=all");
    status(); // let git refresh its own stat cache once, so the next two reads are comparable
    const indexBefore = readFileSync(join(repo, ".git", "index"));
    const headBefore = git(repo, "rev-parse", "HEAD");
    const statusBefore = status();
    idOf(repo);
    expect(readFileSync(join(repo, ".git", "index")).equals(indexBefore)).toBe(true);
    expect(status()).toBe(statusBefore);
    expect(git(repo, "rev-parse", "HEAD")).toBe(headBefore);
  });

  it("removes its temporary index afterwards", () => {
    const repo = makeRepo();
    const scratch = sandbox();
    expect(readTree(repo, { tmpRoot: scratch }).ok).toBe(true);
    expect(readdirSync(scratch)).toEqual([]);
  });

  it("removes its temporary index when a step fails, and reports unknown", () => {
    const repo = makeRepo();
    const scratch = sandbox();
    const reading = workingTreeId(repo, {
      env: isolatedEnv(),
      tmpRoot: scratch,
      run: (args: string[], where: { cwd: string; env: NodeJS.ProcessEnv }) => {
        if (args.includes("write-tree")) {
          // The private index exists by now; the failure must not leave it behind.
          expect(readdirSync(scratch)).toHaveLength(1);
          return { status: 128, stdout: "", stderr: "fatal: forced\n", error: undefined };
        }
        const real = spawnSync("git", args, { cwd: where.cwd, env: where.env, encoding: "utf8" });
        return { status: real.status, stdout: real.stdout, stderr: real.stderr, error: undefined };
      },
    });
    expect(reading.ok).toBe(false);
    expect(reading.ok === false && reading.reason).toContain("write-tree");
    expect(readdirSync(scratch)).toEqual([]);
  });

  it("removes its temporary index when the program cannot be started", () => {
    const repo = makeRepo();
    const scratch = sandbox();
    const reading = workingTreeId(repo, {
      env: isolatedEnv(),
      tmpRoot: scratch,
      run: (args: string[], where: { cwd: string; env: NodeJS.ProcessEnv }) => {
        if (args.includes("add")) throw new Error("spawn exploded");
        const real = spawnSync("git", args, { cwd: where.cwd, env: where.env, encoding: "utf8" });
        return { status: real.status, stdout: real.stdout, stderr: real.stderr, error: undefined };
      },
    });
    expect(reading).toEqual({ ok: false, reason: "spawn exploded" });
    expect(readdirSync(scratch)).toEqual([]);
  });

  it("is unknown outside a repository, never an id", () => {
    const outside = sandbox();
    const scratch = sandbox();
    const reading = workingTreeId(outside, {
      env: { ...isolatedEnv(), GIT_CEILING_DIRECTORIES: tmpdir() },
      tmpRoot: scratch,
    });
    expect(reading.ok).toBe(false);
    expect("id" in reading).toBe(false);
    expect(readdirSync(scratch)).toEqual([]);
  });

  it("is unknown for a directory that does not exist", () => {
    const missing = join(sandbox(), "nope");
    expect(workingTreeId(missing, { env: isolatedEnv() }).ok).toBe(false);
  });
});

describe("the summary says which tree was tested", () => {
  const good = (id: string) => ({ ok: true as const, id });
  const bad = (reason: string) => ({ ok: false as const, reason });
  const readings = (...all: Array<ReturnType<typeof good> | ReturnType<typeof bad>>) => {
    let next = 0;
    return () => all[next++];
  };
  const passing = () => ({ ok: true, detail: "exit 0", ms: 1 });
  const A = "a".repeat(40);
  const B = "b".repeat(40);
  const run = (options: Parameters<typeof execute>[0]) => {
    const lines: string[] = [];
    const code = execute({ platform: "darwin", run: passing, log: (line: string) => lines.push(line), ...options });
    const text = lines.join("\n");
    const last = text.split("\n").filter((line) => line.trim() !== "").at(-1);
    return { code, text, last };
  };

  it("names the tree when both readings agree", () => {
    const { text, code } = run({ readTree: readings(good(A), good(A)) });
    expect(code).toBe(0);
    expect(text).toContain(`tested tree: ${A}`);
    expect(text).not.toContain("CHANGED");
  });

  it("gives both ids and says the result describes neither tree when the tree moved", () => {
    const { text, last } = run({ readTree: readings(good(A), good(B)) });
    expect(text).toContain("TREE CHANGED DURING THE RUN");
    expect(text).toContain(`at start: ${A}`);
    expect(text).toContain(`at end:   ${B}`);
    expect(text).toContain("The working tree changed while the gates ran, so this result does not describe either tree.");
    expect(text).not.toContain("tested tree:");
    // A reader who sees only the last line cannot take it for a clean pass.
    expect(last).toMatch(/INCONCLUSIVE, not a clean pass/);
  });

  it("says the tree could not be read, and why, rather than omitting the line", () => {
    const first = run({ readTree: readings(bad("not a git repository"), good(A)) });
    expect(first.text).toContain("tree: could not be read");
    expect(first.text).toContain("before the first gate: not a git repository");
    const second = run({ readTree: readings(good(A), bad("git add failed: boom")) });
    expect(second.text).toContain("after the last gate: git add failed: boom");
    const both = run({ readTree: readings(bad("x"), bad("y")) });
    expect(both.text).toContain("before the first gate: x");
    expect(both.text).toContain("after the last gate: y");
  });

  it("keeps summarize(outcomes) alone free of tree lines", () => {
    const outcomes = runGates(GATES, { platform: "darwin", log: () => {}, run: passing });
    expect(summarize(outcomes)).not.toMatch(/tested tree|TREE CHANGED|tree: could not/);
  });
});

describe("exit codes with and without --strict-tree", () => {
  const good = (id: string) => ({ ok: true as const, id });
  const A = "a".repeat(40);
  const B = "b".repeat(40);
  const pass = () => ({ ok: true, detail: "exit 0", ms: 1 });
  const failing = (id: string) => (gate: { id: string }) => ({ ok: gate.id !== id, detail: "exit 1", ms: 1 });
  const seq = (...all: Array<{ ok: boolean; id?: string; reason?: string }>) => {
    let next = 0;
    return () => all[next++] as ReturnType<typeof good>;
  };
  const base = { platform: "darwin" as const, log: () => {} };

  it("default: 0 on a pass and 1 on a failure, whatever the tree did", () => {
    for (const trees of [
      [good(A), good(A)],
      [good(A), good(B)],
      [{ ok: false, reason: "no" }, good(A)],
    ]) {
      expect(execute({ ...base, run: pass, readTree: seq(...trees) })).toBe(0);
      expect(execute({ ...base, run: failing("build"), readTree: seq(...trees) })).toBe(1);
    }
  });

  it("--strict-tree: unchanged tree keeps 0 and 1", () => {
    expect(execute({ ...base, strictTree: true, run: pass, readTree: seq(good(A), good(A)) })).toBe(0);
    expect(execute({ ...base, strictTree: true, run: failing("build"), readTree: seq(good(A), good(A)) })).toBe(1);
  });

  it("--strict-tree: a changed or unreadable tree exits with a code distinct from a gate failure", () => {
    expect(EXIT_TREE_UNSTABLE).not.toBe(0);
    expect(EXIT_TREE_UNSTABLE).not.toBe(1);
    expect(EXIT_TREE_UNSTABLE).not.toBe(2);
    expect(execute({ ...base, strictTree: true, run: pass, readTree: seq(good(A), good(B)) })).toBe(EXIT_TREE_UNSTABLE);
    expect(
      execute({ ...base, strictTree: true, run: pass, readTree: seq({ ok: false, reason: "no" }, good(A)) }),
    ).toBe(EXIT_TREE_UNSTABLE);
    expect(
      execute({ ...base, strictTree: true, run: pass, readTree: seq(good(A), { ok: false, reason: "no" }) }),
    ).toBe(EXIT_TREE_UNSTABLE);
  });

  it("--strict-tree: a gate failure still exits 1 when the tree also moved", () => {
    expect(execute({ ...base, strictTree: true, run: failing("build"), readTree: seq(good(A), good(B)) })).toBe(1);
  });

  it("main accepts --strict-tree, documents it, and still rejects other options", () => {
    const logged: string[] = [];
    const realLog = console.log;
    const realError = console.error;
    console.log = (line: string) => logged.push(String(line));
    console.error = () => {};
    try {
      expect(main(["--help"])).toBe(0);
      expect(main(["--bogus"])).toBe(2);
    } finally {
      console.log = realLog;
      console.error = realError;
    }
    const help = logged.join("\n");
    expect(help).toContain("--strict-tree");
    expect(help).toMatch(/Exit codes:.*3/);
    const header = readFileSync(new URL("./ci-local.mjs", import.meta.url), "utf8").split("*/")[0];
    expect(header).toContain("--strict-tree");
    expect(header).toMatch(/Exit codes:.*3/s);
  });
});

describe("Tested-tree: appears only for a complete, passing, stable run", () => {
  const A = "c".repeat(40);
  const B = "d".repeat(40);
  const stable = () => ({ ok: true as const, id: A });
  const pass = () => ({ ok: true, detail: "exit 0", ms: 1 });
  const capture = (options: Parameters<typeof execute>[0]) => {
    const lines: string[] = [];
    execute({ platform: "darwin", run: pass, log: (line: string) => lines.push(line), ...options });
    return lines.join("\n");
  };
  const evidence = /^Tested-tree: /m;

  it("is the last line, with the tree id, when every gate ran and passed on a stable tree", () => {
    const text = capture({ readTree: stable });
    expect(text).toMatch(evidence);
    expect(text.trimEnd().split("\n").at(-1)).toBe(`Tested-tree: ${A}`);
  });

  it("is absent when a gate failed", () => {
    expect(capture({ readTree: stable, run: (g: { id: string }) => ({ ok: g.id !== "build", detail: "exit 1", ms: 1 }) })).not.toMatch(evidence);
  });

  it("is absent when a gate was skipped", () => {
    expect(capture({ readTree: stable, platform: "linux" })).not.toMatch(evidence);
  });

  it("is absent when only some of the gates were given", () => {
    expect(capture({ readTree: stable, gates: GATES.slice(0, 3) })).not.toMatch(evidence);
  });

  it("is absent when the tree changed or could not be read", () => {
    let n = 0;
    expect(capture({ readTree: () => ({ ok: true as const, id: n++ === 0 ? A : B }) })).not.toMatch(evidence);
    let m = 0;
    expect(
      capture({ readTree: () => (m++ === 0 ? { ok: true as const, id: A } : { ok: false as const, reason: "x" }) }),
    ).not.toMatch(evidence);
  });
});
