// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";
import { namedInRustSources, planPullRequest, RUST_INERT, touchesPlatformCode, UI_INERT } from "./ci-plan.mjs";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const read = (file: string) => readFileSync(path.join(ROOT, file), "utf8");
const tracked = (...specs: string[]) => execFileSync("git", ["ls-files", "--", ...specs], { cwd: ROOT, encoding: "utf8" }).split("\n").filter(Boolean);
const plan = (files: string[], named = false, draft = false) => planPullRequest(files, () => named, draft);
const workflows = readdirSync(path.join(ROOT, ".github/workflows")).filter((name) => name.endsWith(".yml"));

describe("ci plan", () => {
  it("runs the suites a change can break and leaves out the others", () => {
    expect(plan(["src-tauri/src/lib.rs"])).toEqual({ rust: true, ui: false, webkit: false, full: false });
    expect(plan(["apps/mobile/lib/main.dart"])).toEqual({ rust: false, ui: false, webkit: false, full: false });
    expect(plan(["public/favicon.svg"])).toEqual({ rust: false, ui: true, webkit: false, full: false });
    expect(plan(["docs/CI.md", "README.md"])).toEqual({ rust: false, ui: false, webkit: false, full: false });
    expect(plan(["README.md", "crates/waylode-term/Cargo.toml"])).toEqual({ rust: true, ui: false, webkit: false, full: false });
  });

  it("runs the Rust suite for a file outside it that a Rust source names", () => {
    expect(plan(["public/favicon.svg"], true).rust).toBe(true);
    expect(plan(["docs/SECURITY.md"], true).rust).toBe(true);
    expect(namedInRustSources("scripts/cloud/bootstrap.sh")).toBe(true);
    expect(namedInRustSources("CHANGELOG.md"), "only vendored test data names it").toBe(false);
    expect(namedInRustSources("src/no-such-file-anywhere.svelte")).toBe(false);
  });

  it("runs both suites for a path nobody classified, and everything when the change is empty", () => {
    expect(plan(["something-new/file.xyz"])).toEqual({ rust: true, ui: true, webkit: false, full: false });
    expect(plan([])).toEqual({ rust: true, ui: true, webkit: true, full: true });
  });

  it("runs the whole matrix when the pipeline itself changes", () => {
    for (const file of [".github/workflows/ci.yml", "scripts/ci-plan.mjs", "scripts/ci-linux-rust-build.sh", "src-tauri/.config/nextest.toml", "rust-toolchain.toml"]) {
      expect(existsSync(path.join(ROOT, file)), file).toBe(true);
      expect(plan([file]), file).toEqual({ rust: true, ui: true, webkit: true, full: true });
    }
  });

  it("runs the WKWebView sweep, and neither other system's Rust suite, for a change to its own programs", () => {
    for (const file of ["scripts/browser-regressions.mjs", "scripts/harness-page-runner.mjs", "scripts/webkit-regressions.swift", "scripts/webkit-allow-list.mjs"]) {
      expect(existsSync(path.join(ROOT, file)), file).toBe(true);
      expect(plan([file]), file).toMatchObject({ webkit: true, full: false });
    }
    expect(read(".github/workflows/ci.yml")).toMatch(/\n {2}frontend-webkit:\n(?: {4}.*\n)*? {4}if: .*needs\.plan\.outputs\.webkit != 'false'/);
  });

  it("notices code for Windows or macOS alone", () => {
    for (const diff of [
      "+++ b/src-tauri/src/enterprise_install/windows.rs\n+let x = 1;",
      "+++ b/src-tauri/tests/windows_runtime.rs\n+let x = 1;",
      "+++ b/src-tauri/src/a.rs\n+    #[cfg(windows)]",
      "+++ b/src-tauri/src/a.rs\n-#[cfg(all(unix, not(windows)))]",
      '+++ b/src-tauri/src/a.rs\n+if cfg!(target_os = "macos") {',
    ]) expect(touchesPlatformCode(diff), diff).toBe(true);
    for (const diff of ["", "+++ b/src-tauri/src/a.rs\n+let windows = open();", '+++ b/src-tauri/src/a.rs\n+#[cfg(target_os = "linux")]']) {
      expect(touchesPlatformCode(diff), diff).toBe(false);
    }
  });

  it("gives a draft the short run, and reruns when it leaves draft", () => {
    expect(plan(["src-tauri/src/lib.rs"], false, true)).toEqual({ rust: false, ui: false, webkit: false, full: false });
    expect(read(".github/workflows/ci.yml")).toMatch(/types: \[[^\]]*\bready_for_review\b/);
  });

  // The plan finds a file by its name in a `.rs` source. A Rust test that reads a
  // whole directory names none of its files, so such a directory must not be inert.
  it("has no Rust source that reads a directory the plan calls inert", () => {
    // git_config_posture.rs, acl_contract.rs and tuning_apply_reach.rs walk these
    // through a path the scan below cannot follow.
    for (const walked of [".githooks", ".github", "crates", "distribution", "plugins", "scripts", "src", "src-tauri/src"]) {
      expect(RUST_INERT.test(`${walked}/x`), walked).toBe(false);
    }
    const seen = new Set<string>();
    for (const file of tracked("src-tauri/*.rs", "crates/*.rs")) {
      if (file.includes("/vendored/") || file.includes("/framework/")) continue;
      for (const [, from] of read(file).matchAll(/CARGO_MANIFEST_DIR"\)\)?\s*\.join\(\s*"(\.\.\/[^"]+)"/g)) {
        const target = path.posix.join("src-tauri", from);
        const full = path.join(ROOT, target);
        if (target.startsWith("..") || !existsSync(full) || !statSync(full).isDirectory()) continue;
        seen.add(target);
        expect(RUST_INERT.test(`${target}/x`), `${file} reads the directory ${target}`).toBe(false);
      }
    }
    expect(seen.size, "the scan found the directories it is for").toBeGreaterThan(0);
  });

  it("has no page that imports from a root the plan calls inert for it", () => {
    let found = 0;
    for (const file of [...tracked("src/*.ts", "src/*.svelte", "harness/*"), "vite.config.ts", "vite.harness.config.ts"]) {
      if (/\.test\.ts$|__tests__\/|\.(?:png|wasm|woff2?)$/.test(file)) continue;
      for (const [, from] of read(file).matchAll(/(?:\bfrom|\bimport)\s*\(?\s*["'](\.[^"']+)["']/g)) {
        const target = path.posix.join(path.posix.dirname(file), from);
        found += 1;
        expect(UI_INERT.test(target), `${file} imports ${target}`).toBe(false);
      }
    }
    expect(found).toBeGreaterThan(1000);
  });
});

describe("runner slots", () => {
  /** The checks the ruleset on `main` requires. A required check that is never reported blocks every merge. */
  it("never lets the plan leave out a job the ruleset requires", () => {
    const jobs = (parseWorkflowYaml(read(".github/workflows/ci.yml")) as Map<string, Map<string, unknown>>).get("jobs") as unknown as Map<string, Map<string, { value: string }>>;
    const unconditional = [...jobs].filter(([, job]) => !job.has("if") && !job.has("needs")).map(([, job]) => job.get("name")?.value);
    expect(unconditional).toEqual(expect.arrayContaining(["Rust Lint (${{ matrix.os }})", "Frontend (${{ matrix.os }})", "Gusset engine (Linux)", "No commit authored as a test fixture"]));
  });

  // A cache a pull request saves can be read by that pull request alone, and
  // fills the repository's 10 GB, which pushed out the ones everybody reads.
  it("saves no build cache from a pull request", () => {
    let checked = 0;
    for (const name of workflows) {
      const text = read(`.github/workflows/${name}`);
      if (!/^ {2}pull_request:/m.test(text)) continue;
      for (const step of text.split(/\n(?=      - )/)) {
        if (/uses: Swatinem\/rust-cache@/.test(step)) expect(step, name).toContain("save-if: ${{ github.ref == 'refs/heads/main' }}");
        else if (/uses: actions\/cache\/save@/.test(step)) expect(step, name).toContain("if: ${{ github.event_name != 'pull_request' }}");
        else continue;
        checked += 1;
      }
    }
    expect(checked).toBeGreaterThan(10);
  });

  // A merge gate that can be skipped, or that leaves a job out, passes a red pull request.
  it("has a merge gate that runs whatever failed and waits for every other check of the code", () => {
    const jobs = (parseWorkflowYaml(read(".github/workflows/ci.yml")) as Map<string, Map<string, unknown>>).get("jobs") as unknown as Map<string, Map<string, unknown>>;
    const gate = jobs.get("merge-gate")!;
    expect((gate.get("if") as { value: string }).value).toBe("${{ !cancelled() }}");
    const needs = (gate.get("needs") as { value: string }[]).map((need) => need.value).sort();
    // arm-bundle runs by hand; reuse-lint and dco-check always report, so the ruleset can name them.
    const left = ["merge-gate", "arm-bundle", "reuse-lint", "dco-check"];
    expect(needs).toEqual([...jobs.keys()].filter((id) => !left.includes(id)).sort());
  });

  // A cancelled run ends only when its last job has, and an `always()` job still
  // queues for a runner first. The push that replaced the run waits behind it.
  it("lets no job outlive a cancelled pull request run", () => {
    let checked = 0;
    for (const name of workflows) {
      const text = read(`.github/workflows/${name}`);
      if (!/^ {2}pull_request:/m.test(text)) continue;
      const jobs = (parseWorkflowYaml(text) as Map<string, Map<string, unknown>>).get("jobs") as unknown as Map<string, Map<string, unknown>>;
      for (const [id, job] of jobs) {
        expect((job.get("if") as { value: string } | undefined)?.value ?? "", `${name} ${id}`).not.toMatch(/always\s*\(/i);
        checked += 1;
      }
    }
    expect(checked).toBeGreaterThan(20);
  });

  it("leaves the shared cache to the jobs pull requests read", () => {
    for (const name of ["coverage.yml", "benches.yml", "test-parallel.yml", "deep-checks.yml", "manvi-compat.yml"]) expect(read(`.github/workflows/${name}`), name).toMatch(/uses: Swatinem\/rust-cache@[\s\S]{0,500}?save-if: false/);
  });

  it("skips a draft's desktop build and starts it when the draft is ready", () => {
    const text = read(".github/workflows/e2e-desktop.yml");
    expect(text).toMatch(/types: \[[^\]]*\bready_for_review\b/);
    expect(text.match(/^ {4}if: \$\{\{ !github\.event\.pull_request\.draft \}\}$/gm)).toHaveLength(2);
  });

  it("finishes the run of a branch and replaces only a pull request's", () => {
    const cancels = (name: string) => /^ {2}cancel-in-progress: (.+)$/m.exec(read(`.github/workflows/${name}`))?.[1];
    expect(cancels("ci.yml")).toBe("${{ github.event_name != 'push' }}");
    // A run started by hand has its own group, so it replaces neither a push nor its place in the queue.
    expect(read(".github/workflows/ci.yml")).toContain("  group: ${{ github.workflow }}-${{ github.ref }}${{ github.event_name == 'workflow_dispatch' && '-by-hand' || '' }}\n");
    expect(cancels("e2e-desktop.yml")).toBe("${{ github.event_name == 'pull_request' }}");
    expect(cancels("coverage.yml")).toBe("false");
  });
});
