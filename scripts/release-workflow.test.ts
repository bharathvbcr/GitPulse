// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { expectedAssetNames, expectedUploadNames, supplementNames } from "./check-release-assets.mjs";
import { parseWorkflowYaml } from "./check-workflows.mjs";
import { BUNDLE_CHECK_BUDGET_MS, COMMAND_TIMEOUT_MS, DOWNLOAD_TIMEOUT_MS, formatChecksumsManifest, runReleaseStage, type Runner } from "./release-state.mjs";

const stateScript = readFileSync(new URL("./release-state.mjs", import.meta.url), "utf8");
const workflow = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
// The platform builds are a reusable workflow, shared with nightly.yml; release.yml's `release` job only calls it.
const buildWorkflow = readFileSync(new URL("../.github/workflows/build-installers.yml", import.meta.url), "utf8");
// Signing is a reusable workflow too: the one place that reads the Tauri signing key.
const signWorkflow = readFileSync(new URL("../.github/workflows/sign-installers.yml", import.meta.url), "utf8");
const nightlyWorkflow = readFileSync(new URL("../.github/workflows/nightly.yml", import.meta.url), "utf8");
// sign and publish fetch the installers through this action, each artifact by its exact name.
const downloadAction = readFileSync(new URL("../.github/actions/download-release-assets/action.yml", import.meta.url), "utf8");

/** Job ids of a workflow file, in file order. */
const jobNamesOf = (text: string) => [...text.slice(text.indexOf("\njobs:\n")).matchAll(/\n {2}([a-z][a-z0-9_-]*):\n/g)].map(match => match[1]);
/** One job's block in a workflow file: from its key up to the next job's key, or the end of the file. */
function jobIn(text: string, name: string): string {
  const jobsSection = text.slice(text.indexOf("\njobs:\n"));
  const start = jobsSection.indexOf(`\n  ${name}:\n`);
  if (start < 0) return "";
  const rest = jobsSection.slice(start + 1);
  const next = rest.search(/\n {2}[a-z][a-z0-9_-]*:\n/);
  return next < 0 ? rest : rest.slice(0, next + 1);
}
/** The job ids a job block waits for. */
const needsIn = (block: string) => /^ {4}needs: \[([^\]]*)\]$/m.exec(block)?.[1].split(",").map(id => id.trim()) ?? [];

/** release.yml's jobs. */
const jobNames = jobNamesOf(workflow);
const job = (name: string) => jobIn(workflow, name);
const needs = (name: string) => needsIn(job(name));
/** build-installers.yml's jobs: the platform builds that release.yml's `release` job calls. */
const buildJobNames = jobNamesOf(buildWorkflow);
const buildJob = (name: string) => jobIn(buildWorkflow, name);
/** The repository's own workflow a job calls, when it is a `uses:` job. */
const calledWorkflow = (block: string) => /^ {4}uses: \.\/\.github\/workflows\/([a-z-]+\.yml)$/m.exec(block)?.[1];
const calledText: Record<string, string> = { "build-installers.yml": buildWorkflow, "sign-installers.yml": signWorkflow };

/**
 * Every way the `permissions:` key at `indent` spaces grants write access; null
 * when the text has no such key. Anything that is not plainly read-only counts:
 * a scalar other than `read-all` or `{}` (`write-all`, a flow-style map), and
 * any entry that is neither `read` nor `none` or that cannot be read. The map is
 * read line by line up to the next key at that indent or above, so a blank line
 * or a comment inside it does not end it.
 */
function grantsAt(text: string, indent: number): string[] | null {
  const lines = text.split("\n");
  const key = `${" ".repeat(indent)}permissions:`;
  const at = lines.findIndex((line) => line.startsWith(key));
  if (at < 0) return null;
  const grants: string[] = [];
  const scalar = lines[at].slice(key.length).replace(/\s+#.*$/, "").trim();
  if (scalar !== "" && scalar !== "read-all" && scalar !== "{}") grants.push(`permissions: ${scalar}`);
  for (const line of lines.slice(at + 1)) {
    const body = line.trim();
    if (body === "" || body.startsWith("#")) continue;
    if (line.length - line.trimStart().length <= indent) break;
    const entry = /^([a-z-]+): *([^\s#]+)/.exec(body);
    if (!entry) grants.push(`unreadable: ${body}`);
    else if (entry[2] !== "read" && entry[2] !== "none") grants.push(`${entry[1]}: ${entry[2]}`);
  }
  return grants;
}

/** The write grants of a job block; empty when the job is read-only or has no permissions of its own. */
const writeGrants = (block: string) => grantsAt(block, 4) ?? [];

/**
 * Workflow-level grants that are not read-only. A job with no permissions block
 * of its own inherits these, so one writable scope here reaches every such job.
 */
const workflowWriteGrants = (text: string) => grantsAt(text, 0) ?? ["no workflow-level permissions block"];

/** True when a job block names a token: a secret, a token variable, or the `github.token` expression. */
const holdsToken = (block: string) => /secrets\.|GH_TOKEN|GITHUB_TOKEN|github\.token/.test(block);

/** A job's steps, in order. */
const steps = (block: string) => block.slice(block.indexOf("\n    steps:\n")).split(/\n(?= {6}- )/).slice(1);

/**
 * True when the job's first step checks out the release tag and its second step
 * compares that checkout with the commit preflight identified, stopping the job
 * when they differ. Nothing from the checkout can then run before the comparison.
 * The comparison has to run every time and its failure has to fail the job: a
 * step-level `if`, or `continue-on-error` on the step or the job, is refused.
 */
function pinsCheckoutFirst(block: string): boolean {
  const [first = "", second = ""] = steps(block);
  return first.includes("uses: actions/checkout@")
    && first.includes("ref: refs/tags/${{ env.RELEASE_TAG }}")
    && second.includes("- name: Confirm Checkout Is The Preflight Commit")
    && second.includes("PREFLIGHT_COMMIT: ${{ needs.preflight.outputs.commit }}")
    && exitsWhenHeadDiffers(second)
    && !/^ {8}(?:if|continue-on-error):/m.test(second)
    && !/^ {4}continue-on-error:/m.test(block);
}

/**
 * True when the step's script has `exit 1` inside the `if` that compares HEAD
 * with the preflight commit. Read line by line: a pattern that skips "any
 * lines" up to the exit backtracks on a long run of blank ones.
 */
function exitsWhenHeadDiffers(step: string): boolean {
  const lines = step.split("\n").map((line) => line.trim());
  const opens = lines.indexOf('if [ "$head" != "$PREFLIGHT_COMMIT" ]; then');
  if (opens < 0) return false;
  const closes = lines.indexOf("fi", opens);
  return closes > opens && lines.slice(opens + 1, closes).includes("exit 1");
}

describe("release workflow contracts", () => {
  it("reads workflow-level grants, token use and the order of the first steps", () => {
    expect(workflowWriteGrants("name: X\npermissions:\n  contents: read\n\njobs:\n")).toEqual([]);
    expect(workflowWriteGrants("name: X\npermissions:\n  contents: read\n  id-token: write\n\njobs:\n")).toEqual(["id-token: write"]);
    expect(workflowWriteGrants("name: X\npermissions: write-all\n\njobs:\n")).toEqual(["permissions: write-all"]);
    expect(workflowWriteGrants("name: X\n\njobs:\n")).toEqual(["no workflow-level permissions block"]);
    // A blank line inside the map does not end it.
    expect(workflowWriteGrants("name: X\npermissions:\n  contents: read\n\n  id-token: write\n\njobs:\n")).toEqual(["id-token: write"]);

    expect(holdsToken("        with:\n          token: ${{ github.token }}\n")).toBe(true);
    expect(holdsToken("        env:\n          GH_TOKEN: x\n")).toBe(true);
    expect(holdsToken("        run: bun run check\n")).toBe(false);

    const checkout = "      - name: Checkout Release Tag\n        uses: actions/checkout@abc # v7\n        with:\n          ref: refs/tags/${{ env.RELEASE_TAG }}\n";
    const confirm = "      - name: Confirm Checkout Is The Preflight Commit\n        env:\n          PREFLIGHT_COMMIT: ${{ needs.preflight.outputs.commit }}\n        run: |\n          head=$(git rev-parse HEAD)\n          if [ \"$head\" != \"$PREFLIGHT_COMMIT\" ]; then\n            echo \"moved\"\n            exit 1\n          fi\n";
    const build = "      - name: Build\n        run: bun run build\n";
    const jobOf = (...stepText: string[]) => `  example:\n    runs-on: ubuntu-latest\n    steps:\n${stepText.join("\n")}`;
    expect(pinsCheckoutFirst(jobOf(checkout, confirm, build))).toBe(true);
    // Code from the checkout running before the comparison, and a comparison that does not stop the job.
    expect(pinsCheckoutFirst(jobOf(checkout, build, confirm))).toBe(false);
    expect(pinsCheckoutFirst(jobOf(build, checkout, confirm))).toBe(false);
    expect(pinsCheckoutFirst(jobOf(checkout, confirm.replace("            exit 1\n", ""), build))).toBe(false);
    // An exit after the `fi` is not the comparison's.
    expect(pinsCheckoutFirst(jobOf(checkout, confirm.replace("            exit 1\n          fi\n", "          fi\n          exit 1\n"), build))).toBe(false);
    // Thousands of blank lines where the exit should be: answered at once, where a
    // pattern skipping "any lines" up to the exit would try every way to split them.
    expect(pinsCheckoutFirst(jobOf(checkout, confirm.replace("            exit 1\n", "  \n".repeat(5000)), build))).toBe(false);
    expect(pinsCheckoutFirst(jobOf(checkout.replace("refs/tags/${{ env.RELEASE_TAG }}", "${{ needs.preflight.outputs.commit }}"), confirm, build))).toBe(false);
    // A comparison that can be skipped, or whose failure does not fail the job.
    const confirmWith = (key: string) => confirm.replace("        env:\n", `        ${key}\n        env:\n`);
    expect(pinsCheckoutFirst(jobOf(checkout, confirmWith("if: github.event_name == 'push'"), build))).toBe(false);
    expect(pinsCheckoutFirst(jobOf(checkout, confirmWith("continue-on-error: true"), build))).toBe(false);
    expect(pinsCheckoutFirst(jobOf(checkout, confirm, build).replace("    runs-on:", "    continue-on-error: true\n    runs-on:"))).toBe(false);
  });

  it("recognises every form of a write grant on a job", () => {
    const jobWith = (permissions: string) => `  example:\n    name: Example\n${permissions}    runs-on: ubuntu-latest\n`;
    expect(writeGrants(jobWith(""))).toEqual([]);
    expect(writeGrants(jobWith("    permissions:\n      contents: read\n"))).toEqual([]);
    expect(writeGrants(jobWith("    permissions: read-all # every scope, read\n"))).toEqual([]);
    expect(writeGrants(jobWith("    permissions: {}\n"))).toEqual([]);
    expect(writeGrants(jobWith("    permissions:\n      contents: none\n"))).toEqual([]);
    // A `: write$` match on the block misses each of the next three.
    expect(writeGrants(jobWith("    permissions: write-all\n"))).toEqual(["permissions: write-all"]);
    expect(writeGrants(jobWith("    permissions: { contents: write }\n"))).toEqual(["permissions: { contents: write }"]);
    expect(writeGrants(jobWith("    permissions:\n      contents: write # upload\n"))).toEqual(["contents: write"]);
    expect(writeGrants(jobWith("    permissions:\n      # why\n      contents: read\n      id-token: write\n"))).toEqual(["id-token: write"]);
    // A blank line or an unindented comment inside the map does not end it, and
    // an entry that cannot be read counts as a grant.
    expect(writeGrants(jobWith("    permissions:\n      contents: read\n\n      checks: write\n"))).toEqual(["checks: write"]);
    expect(writeGrants(jobWith("    permissions:\n      contents: read\n# note\n      checks: write\n"))).toEqual(["checks: write"]);
    expect(writeGrants(jobWith("    permissions:\n      contents : write\n"))).toEqual(["unreadable: contents : write"]);
  });

  it("runs every repository contract gate before any job that can write to the release", () => {
    const tests = job("tests");
    expect(tests).toContain("run: bun run check:ipc");
    expect(tests).toContain("run: bun run check:types");
    expect(tests).toContain("run: bun run check:brand-assets");
    expect(tests).toContain("cargo fmt --manifest-path crates/waylode-worktree/Cargo.toml -- --check");
    expect(tests).toContain("cargo clippy --manifest-path crates/waylode-worktree/Cargo.toml --locked --all-targets -- -D warnings");
    expect(tests).toContain("cargo test --manifest-path crates/waylode-worktree/Cargo.toml --locked --no-fail-fast -- --test-threads=1");
    expect(tests).toContain("cargo test --manifest-path src-tauri/Cargo.toml --locked --no-fail-fast -- --nocapture --test-threads=1");
    // The version and changelog gates are all of preflight, the job every other
    // job needs: a wrong version stops the run before a build or a test starts.
    const preflight = job("preflight");
    expect(preflight).toContain("run: bun run check:release");
    expect(preflight).toContain("run: bun run release:notes");
    expect(preflight).not.toContain("apt-get");
    expect(preflight).not.toMatch(/\bcargo /);
    expect(preflight).not.toContain("bun install");
  });

  it("runs the tests beside the builds and lets no job write to the release or read a secret before they pass", () => {
    // Core release run 47635513607: 86 minutes of pre-flight, then a 189-minute macOS
    // build that had waited for it. Nothing the tests check is an input to a build.
    expect(jobNames).toEqual(["preflight", "tests", "prepare", "release", "sign", "headless-cli", "headless-suite", "sbom", "publish", "attest", "sign-manifests", "verify"]);
    expect(needs("preflight")).toEqual([]);
    expect(needs("tests")).toEqual(["preflight"]);
    expect(needs("release")).toEqual(["preflight"]);
    expect(needs("headless-cli")).toEqual(["preflight"]);
    expect(needs("headless-suite")).toEqual(["preflight"]);
    expect(needs("sbom")).toEqual(["preflight"]);
    expect(needs("prepare")).toEqual(["preflight", "tests"]);
    expect(needs("sign")).toEqual(["preflight", "tests", "prepare", "release", "headless-suite"]);
    // The builds are build-installers.yml: a matrix for Linux and Windows and three jobs for macOS.
    expect(calledWorkflow(job("release"))).toBe("build-installers.yml");
    expect(job("release")).toContain("      commit: ${{ needs.preflight.outputs.commit }}\n");
    expect(buildJobNames).toEqual(["build", "macos-frontend", "macos-arch", "macos-bundle"]);
    expect(needsIn(buildJob("build"))).toEqual([]);
    expect(needsIn(buildJob("macos-frontend"))).toEqual([]);
    expect(needsIn(buildJob("macos-arch"))).toEqual(["macos-frontend"]);
    expect(needsIn(buildJob("macos-bundle"))).toEqual(["macos-arch"]);
    // The workflow default is read-only, so a job with no permissions block cannot write.
    expect(workflowWriteGrants(workflow)).toEqual([]);
    for (const name of jobNames) {
      if (needs(name).includes("tests")) continue;
      // preflight, the tests themselves and the builds: read-only, and no token.
      // A job that calls a workflow is judged with that workflow's text: its own
      // block shows neither the secrets nor the permissions the called jobs have.
      const block = job(name);
      const called = calledWorkflow(block);
      const reach = called === undefined ? block : `${block}\n${calledText[called] ?? ""}`;
      if (called !== undefined) {
        const text = calledText[called];
        expect(text, `${name} calls ${called}, which this test does not read`).toBeDefined();
        expect(workflowWriteGrants(text), `${called} can write but ${name} does not wait for the tests`).toEqual([]);
        for (const inner of jobNamesOf(text)) {
          expect(writeGrants(jobIn(text, inner)), `${called} ${inner} can write but ${name} does not wait for the tests`).toEqual([]);
        }
      }
      expect(writeGrants(block), `${name} can write but does not wait for the tests`).toEqual([]);
      expect(holdsToken(reach), `${name} holds a token but does not wait for the tests`).toBe(false);
    }
    // sign passes the signing secrets by name to the workflow it calls, which reads
    // them. It holds no repository token, and it waits for the tests.
    expect(calledWorkflow(job("sign"))).toBe("sign-installers.yml");
    expect(holdsToken(job("sign"))).toBe(true);
    // The signing secrets are all it passes: no repository token, and no write grant.
    expect(job("sign")).not.toMatch(/GH_TOKEN|GITHUB_TOKEN|github\.token/i);
    expect(writeGrants(job("sign"))).toEqual([]);
    expect(needs("sign")).toContain("tests");
    expect(holdsToken(signWorkflow)).toBe(true);
    for (const name of ["prepare", "publish", "verify"]) {
      expect(writeGrants(job(name)), name).toEqual(["contents: write"]);
      expect(needs(name), name).toContain("preflight");
      expect(needs(name), name).toContain("tests");
    }
    expect(writeGrants(job("attest")), "attest").toEqual(["contents: write", "id-token: write", "attestations: write"]);
    expect(needs("attest"), "attest").toContain("preflight");
    expect(needs("attest"), "attest").toContain("tests");
    // The tests run on the commit preflight identified (checked out by tag, then
    // compared), and a failure is named in the verdict, which is written whatever
    // happened.
    for (const name of ["tests", "headless-cli", "headless-suite", "sbom"]) {
      const block = job(name);
      expect(block, name).not.toContain("ref: ${{ needs.preflight.outputs.commit }}");
      // The comparison is the step right after the checkout: nothing from the checkout runs before it.
      expect(pinsCheckoutFirst(block), name).toBe(true);
    }
    // The build jobs are handed that commit as an input, and each checks it out
    // by SHA as its first step: a tag moved after preflight cannot reach them.
    for (const name of buildJobNames) {
      const [first = ""] = steps(buildJob(name));
      expect(first, name).toContain("uses: actions/checkout@");
      expect(first, name).toContain("          ref: ${{ inputs.commit }}\n");
      expect(buildJob(name).split("uses: actions/checkout@"), name).toHaveLength(2);
    }
    expect(buildWorkflow).not.toContain("refs/tags/");
    const verify = job("verify");
    expect(verify).toContain("if: always()");
    expect(verify).toContain('if [ "${{ needs.tests.result }}" != "success" ]; then');
    // After a failed tests job, "Re-run failed jobs" signs and publishes the installers
    // the first attempt built. They have to outlive more than a day for that, so a
    // release asks for a week; a nightly, which runs daily, keeps the default day.
    expect(job("release")).toContain("      retention-days: 7\n");
    expect(job("headless-cli")).toContain("retention-days: 7");
    expect(job("headless-suite")).toContain("retention-days: 7");
    const retention = buildWorkflow.slice(buildWorkflow.indexOf("      retention-days:\n"), buildWorkflow.indexOf("\njobs:\n"));
    expect(retention).toContain("        type: number\n");
    expect(retention).toContain("        default: 1\n");
    const uploads = buildWorkflow.split("uses: actions/upload-artifact@").slice(1).map(step => step.split("\n      - name:")[0]);
    expect(uploads).toHaveLength(4);
    for (const upload of uploads) expect(upload).toContain("          retention-days: ${{ inputs.retention-days }}\n");
    expect(calledWorkflow(jobIn(nightlyWorkflow, "build"))).toBe("build-installers.yml");
    expect(jobIn(nightlyWorkflow, "build")).not.toContain("retention-days");
    // publish waits for the signatures, headless CLI archives, and headless suite archives as it waits for the builds, and verify names every job it reports.
    expect(needs("publish")).toEqual(["preflight", "tests", "prepare", "release", "sign", "headless-cli", "headless-suite"]);
    for (const name of ["release", "sign", "headless-cli", "headless-suite", "sbom", "publish", "attest", "sign-manifests"]) {
      expect(needs("verify"), name).toContain(name);
      expect(verify, name).toContain(`needs.${name}.result }}" != "success"`);
    }
  });

  it("builds and stages manvi-desktop from Manvi/native with musl-gcc on Linux musl", () => {
    const headlessSuite = job("headless-suite");
    const suiteSteps = steps(headlessSuite);
    const buildManvi = suiteSteps.find((step) => step.includes("- name: Build Manvi Binaries")) ?? "";
    const stageSuite = suiteSteps.find((step) => step.includes("- name: Stage Unified Headless Suite Archive")) ?? "";

    expect(buildManvi).toContain('if [[ "$TARGET" == *-linux-musl ]]; then');
    expect(buildManvi).toContain('export CC="musl-gcc"');
    expect(buildManvi).toContain(
      'cargo build --manifest-path _suite_deps/Manvi/native/Cargo.toml --locked --release --target "$TARGET" -p manvi-desktop --bin manvi-desktop',
    );
    expect(suiteSteps.find((step) => step.includes("- name: Build Go Programs"))).toContain(
      'CGO_ENABLED=0 go build -o "${RUNNER_TEMP}/manvi-proxy-bridge" ./cmd/manvi-proxy-bridge',
    );
    expect(stageSuite).toContain(
      'cp "_suite_deps/Manvi/native/target/${TARGET}/release/manvi-desktop${EXT}" "${STAGE_DIR}/manvi-desktop${EXT}"',
    );
    expect(stageSuite).toContain('cp "${RUNNER_TEMP}/manvi-proxy-bridge" "${STAGE_DIR}/manvi-proxy-bridge"');
    expect(stageSuite).toContain("expected+=(manvi-proxy-bridge)");
    expect(headlessSuite).not.toContain("_suite_deps/Manvi/crates/manvi-desktop");
  });

  it("links the C runtime into the Windows archive programs, not through the installer builds", () => {
    const builds = [job("headless-cli"), job("headless-suite")].flatMap(steps).filter((step) => /^ +cargo build /m.test(step));
    expect(builds).toHaveLength(4);
    for (const build of builds) {
      for (const target of ["X86_64", "AARCH64"]) {
        expect(build).toContain(`          CARGO_TARGET_${target}_PC_WINDOWS_MSVC_RUSTFLAGS: "-C target-feature=+crt-static"\n`);
      }
    }
    // The app gets its runtime from tauri-build. RUSTFLAGS would replace the flags above.
    expect(buildWorkflow).not.toContain("crt-static");
    expect(workflow).not.toMatch(/^\s+(CARGO_ENCODED_)?RUSTFLAGS:/m);
  });

  it("uses exact asset-manifest verification after the matrix completes", () => {
    expect(stateScript).toContain("inspectReleaseAssets({ tag, json: release })");
    expect(workflow).not.toContain("grep -qE");
  });

  it("takes the release body from the changelog, not a literal block", () => {
    expect(workflow).toContain("bun run release:notes -- --tag");
    expect(stateScript).toContain('extractNotes(readFileSync(path.join(REPO_ROOT, "CHANGELOG.md"), "utf8"), tag)');
    expect(stateScript).toContain("confirmed.body !== notes");
    // the old block described v0.0.3 whatever tag was being built
    expect(workflow).not.toContain("GitPulse v__VERSION__ introduces");
  });

  it("does not funnel changelog notes through GITHUB_ENV", () => {
    // v0.0.5 notes are 54 KB; GitHub caps a GITHUB_ENV variable at 48 KB.
    // Writing them there fails the job after the binaries have already built.
    expect(workflow).not.toContain("RELEASE_NOTES<<");
    expect(workflow).not.toContain("${{ env.RELEASE_NOTES }}");
  });

  it("fails preflight when the tag has no changelog section", () => {
    expect(job("preflight")).toContain("run: bun run release:notes -- --tag \"$RELEASE_TAG\"");
  });

  it("uses tauri-action v1's uploadUpdaterJson input, not the v0 name", () => {
    // v1 renamed includeUpdaterJson; the old key is ignored and the default
    // (true) would start publishing latest.json without a decision.
    expect(buildWorkflow).toContain("uploadUpdaterJson: false");
    expect(buildWorkflow).not.toMatch(/^\s*includeUpdaterJson:/m);
    expect(workflow).not.toMatch(/^\s*includeUpdaterJson:/m);
  });
});

it("pins all build and verification jobs to the preflight commit", () => {
  const builds = workflow.slice(workflow.indexOf("\n  release:"));
  expect(builds).not.toContain("ref: ${{ env.RELEASE_TAG }}");
  expect(builds).toContain("ref: ${{ needs.preflight.outputs.commit }}");
  expect(builds).toContain("RELEASE_ID: ${{ needs.prepare.outputs.release_id }}");
});

it("guards draft identity before uploads and verifies the notes round trip", () => {
  expect(workflow).toContain("bun scripts/release-state.mjs prepare");
  expect(stateScript).toContain("releases?per_page=100");
  expect(workflow).toContain("bun scripts/release-state.mjs check");
  expect(workflow).toContain("bun scripts/release-state.mjs finalize");
});

it("keeps compile jobs contents:read without tauri-action upload tokens and uploads into the prepared release id in publish", () => {
  const release = buildWorkflow;
  expect(release).toContain("contents: read");
  expect(release).not.toContain("contents: write");
  expect(release).not.toContain("GITHUB_TOKEN");
  expect(release).not.toContain("releaseId:");
  expect(release).not.toMatch(/^\s+tagName:/m);
  expect(release).not.toMatch(/^\s+releaseCommitish:/m);
  expect(release).toContain("uploadUpdaterJson: false");

  const publish = workflow.slice(workflow.indexOf("\n  publish:"), workflow.indexOf("\n  attest:"));
  expect(publish).toContain("needs: [preflight, tests, prepare, release, sign, headless-cli, headless-suite]");
  expect(publish).toContain("contents: write");
  expect(publish).toContain("RELEASE_ID: ${{ needs.prepare.outputs.release_id }}");
  expect(publish).toContain("bun scripts/release-state.mjs check");
  expect(publish).not.toMatch(/^\s+tagName:/m);
  expect(publish).not.toMatch(/^\s+releaseCommitish:/m);
});

it("runs the macOS build through the package tauri script so the codesign shim is reached", () => {
  // tauri-action finds bun.lock and runs `bun tauri`, which resolves to the
  // package.json tauri script, only when the action does not set tauriScript. That script is scripts/tauri.mjs,
  // which prepends scripts/bin so its codesign wraps the system tool.
  expect(workflow).not.toMatch(/^\s*tauriScript:/m);
  expect(buildWorkflow).not.toMatch(/^\s*tauriScript:/m);
  const pkg = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8"));
  expect(pkg.scripts.tauri).toBe("bun scripts/tauri.mjs");
});


it("supports hosted runners without an external devmap CLI and reports that absence", () => {
  const line = workflow.split("\n").find(line => line.includes("run: bun run check:vendor-schema"));
  expect(line).toBeDefined();
  const extra = line?.split(" -- ")[1]?.trim().split(/\s+/) ?? [];
  const result = spawnSync(process.execPath, [fileURLToPath(new URL("./check-vendor-schema.mjs", import.meta.url)), ...extra], {
    encoding: "utf8", env: {...process.env, PATH: "", Path: ""}, timeout: 5_000,
  });
  expect(result.status, result.stdout + result.stderr).toBe(0);
  expect(result.stdout).toContain("CLI unavailable");
});

it("pins third-party actions to the commit their tag resolved to", () => {
  const both = `${workflow}\n${buildWorkflow}\n${signWorkflow}`;
  const uses = [...both.matchAll(/^\s*uses:\s+(\S+)/gm)].map((match) => match[1]);
  // The only unpinned references allowed are the repository's own reusable workflows.
  const local = ["./.github/workflows/build-installers.yml", "./.github/workflows/sign-installers.yml", "./.github/actions/download-release-assets"];
  const floating = uses.filter((use) => !/@[0-9a-f]{40}$/.test(use) && !local.includes(use));
  expect(floating).toEqual([]);
  for (const pin of [
    // The stable branch's head. That branch's action.yml defaults `toolchain`
    // to stable, so the pin freezes the action's code and keeps its behaviour.
    "dtolnay/rust-toolchain@b725eda525362e7cf34af9a7243cac1e3f01a7ec # stable",
    "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7",
    "oven-sh/setup-bun@0c5077e51419868618aeaa5fe8019c62421857d6 # v2",
    "Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2",
    "tauri-apps/tauri-action@2bdb93444bec41549fade7826d20ae1631b599eb # v1",
    "taiki-e/install-action@fa9a24974447b01f323a039fb99616ba813a2037 # v2",
    "anchore/sbom-action@dfcb83b97731532d72be422cbc51ee64adb6fd56 # v0.24.4",
    "sigstore/cosign-installer@881c63bd87e38389154debd8331404ce7ca8a3ab # v4.1.4",
    "actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2",
  ]) {
    expect(both).toContain(`uses: ${pin}`);
  }
});

it("does not persist credentials from any checkout", () => {
  const steps = workflow.split(/\n(?= {6}- )/);
  const checkouts = steps.filter((step) => step.includes("uses: actions/checkout@"));
  // preflight, tests, prepare, headless-cli, headless-suite (3 checkouts), sbom, publish, attest, sign-manifests, verify; the build and sign checkouts live in the reusable workflows.
  expect(checkouts).toHaveLength(12);
  for (const step of checkouts) {
    expect(step).toContain("persist-credentials: false");
  }
  for (const reusable of [buildWorkflow, signWorkflow]) {
    const own = reusable.split(/\n(?= {6}- )/).filter((step) => step.includes("uses: actions/checkout@"));
    expect(own.length).toBeGreaterThan(0);
    for (const step of own) expect(step).toContain("persist-credentials: false");
  }
});

it("does not run dependency scripts in compile jobs and splits contents:write into publish", () => {
  const release = buildWorkflow;
  expect(release).toContain("contents: read");
  expect(release).not.toContain("contents: write");
  expect(release).toContain("run: bun install --frozen-lockfile --ignore-scripts");
  expect(release).not.toContain("run: bun install --frozen-lockfile\n");

  const publish = workflow.slice(workflow.indexOf("\n  publish:"), workflow.indexOf("\n  attest:"));
  expect(publish).toContain("contents: write");
  expect(publish).not.toContain("bun install");
});

it("fails the release when any platform leg fails rather than publishing a partial draft", () => {
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  expect(verify).toContain("if: always()");
  expect(verify).toContain("needs.release.result");
  expect(verify).toContain("needs.publish.result");
  expect(verify).toContain("do not publish it");
});

it("builds Linux aarch64 and Windows arm64 on native runners with the Linux dependencies installed", () => {
  const release = buildJob("build");
  for (const platform of ["ubuntu-22.04", "ubuntu-22.04-arm", "windows-latest", "windows-11-arm"]) {
    expect(release).toContain(`- platform: '${platform}'`);
  }
  // macOS is the macos-* jobs, and its installers still arrive under the leg's artifact name.
  expect(release).not.toContain("- platform: 'macos-latest'");
  expect(buildJob("macos-bundle")).toContain("name: release-assets-macos-latest");
  expect(release).toContain("if: startsWith(matrix.platform, 'ubuntu-')");
});

it("opens the bundled installers in verify, with the tools the runner image already has", () => {
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  const finalize = verify.indexOf("bun scripts/release-state.mjs finalize");
  expect(finalize).toBeGreaterThan(0);
  // finalize refuses to run without a download directory, so it must be set
  // in the same step; and ten minutes was sized before seven downloads.
  const step = verify.slice(verify.lastIndexOf("      - name:", finalize), finalize);
  expect(step).toContain("RELEASE_DOWNLOAD_DIR: ${{ runner.temp }}/bundles");
  expect(verify).toContain("timeout-minutes: 25");
  expect(verify).not.toContain("timeout-minutes: 10");
  // 7-Zip opens MSI and NSIS; it ships on the image (p7zip-full pulls in
  // 7zip), so nothing is installed and a missing tool fails by name.
  expect(verify).not.toMatch(/apt-get|apt install|msitools/);
  // One `command -v` per tool: `command -v a b` exits 0 when only one is found.
  expect(verify.slice(0, finalize)).toMatch(/command -v 7z\n\s+command -v gh\n/);
  expect(verify).toContain("The dmg, both rpms and both AppImages are not opened.");
  // A beta ships no rpm (scripts/check-release-assets.mjs bundleArgs), and the
  // summary says so rather than claiming twelve installers and two rpms.
  expect(verify).toContain('if [[ "$RELEASE_TAG" == *-beta.* ]]; then');
  expect(verify).toContain("All ten installers (a beta ships no .rpm)");
  expect(verify).toContain("The dmg and both AppImages are not opened.");
  // The names it requires come from Cargo.toml, not from this workflow.
  expect(verify).not.toContain("waylode-hook");
  expect(stateScript).toContain('declaredBinaryNames(readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml")');
  expect(stateScript).toContain("downloadDir: process.env.RELEASE_DOWNLOAD_DIR");
});

/**
 * The `gh` and `git` calls `finalize` makes through its runner, counted by
 * running it against a fake one with the download and the inspection stubbed:
 * the check's own budget is spent elsewhere, so these are the calls that sit
 * around it and each can take COMMAND_TIMEOUT_MS.
 */
function boundedCallsInFinalize(): number {
  const commit = "a".repeat(40);
  const supplements = supplementNames("1.2.3");
  const checksumsName = supplements.checksums;
  const excludedFromSums = new Set([supplements.checksums, supplements.checksumsBundle, supplements.spdxBundle, supplements.cargoBundle, supplements.suiteLockBundle]);
  const rawBytes = (name: string) => Buffer.from(`bytes:${name}`);
  const rawDigest = (name: string) => `sha256:${createHash("sha256").update(rawBytes(name)).digest("hex")}`;
  const sumsBytes = Buffer.from(
    formatChecksumsManifest(
      expectedAssetNames("1.2.3")
        .filter((name) => !excludedFromSums.has(name))
        .map((name) => ({ name, digest: rawDigest(name) })),
    ),
    "utf8",
  );
  const stubBytes = (name: string) => (name === checksumsName ? sumsBytes : rawBytes(name));
  const digest = (name: string) => `sha256:${createHash("sha256").update(stubBytes(name)).digest("hex")}`;
  let release: Record<string, unknown> = {
    id: 42, tag_name: "v1.2.3", name: "Waylode v1.2.3", target_commitish: commit, draft: true, prerelease: false,
    immutable: false, published_at: null, body: "pending",
    assets: expectedAssetNames("1.2.3").map((name, index) => ({id: index + 1, name, size: stubBytes(name).length, state: "uploaded", digest: digest(name)})),
  };
  let calls = 0;
  const run: Runner = (program, args, input) => {
    calls += 1;
    if (program === "git") return {status: 0, failed: false, stdout: args[0] === "rev-parse" ? commit : `${commit}\trefs/tags/v1.2.3\n`};
    if (args[3] === "PATCH") release = {...release, ...JSON.parse(input ?? "{}")};
    return {status: 0, failed: false, stdout: `HTTP/2.0 200 Status\nContent-Type: application/json\r\n\r\n${JSON.stringify(release)}`};
  };
  const downloadDir = mkdtempSync(path.join(tmpdir(), "waylode-finalize-calls-"));
  try {
    const result = runReleaseStage({
      stage: "finalize", repo: "owner/repo", tag: "v1.2.3", commit, releaseId: "42", notes: "notes", downloadDir,
      binaries: ["waylode", "waylode-hook", "waylode-mcp", "waylode-ptyd", "waylode-rustc", "wayloded", "wl"],
      fetchAsset: ({asset, dest}) => writeFileSync(dest, stubBytes(asset.name)),
      inspect: ({files}) => ({ok: true, invalid: false, violations: [], opened: Object.keys(files), coverage: "opened 7 of 12 installers"}),
    }, run);
    expect(result.stage).toBe("finalize");
  } finally {
    rmSync(downloadDir, {recursive: true, force: true});
  }
  return calls;
}

it("sizes the bundle-check budget so it and the rest of the verify job fit inside timeout-minutes", () => {
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  const limit = Number(/timeout-minutes:\s*(\d+)/.exec(verify)?.[1]);
  expect(limit).toBeGreaterThan(0);
  // The job spends, besides the budget: 3 min of checkout, setup-bun and the
  // tool check (an allowance, not measured), and COMMAND_TIMEOUT_MS for each
  // bounded call finalize makes. The call count is measured, so a new call
  // fails this until the budget or the allowance is revisited.
  const calls = boundedCallsInFinalize();
  expect(calls).toBeGreaterThan(0);
  const budgetMinutes = BUNDLE_CHECK_BUDGET_MS / 60_000;
  const setupMinutes = 3;
  const callMinutes = (calls * COMMAND_TIMEOUT_MS) / 60_000;
  const total = budgetMinutes + setupMinutes + callMinutes;
  expect(limit - total, `${budgetMinutes} + ${setupMinutes} + ${callMinutes} = ${total} min of ${limit}`).toBeGreaterThanOrEqual(2);
  // The documented sum is the measured one.
  expect(stateScript).toContain(`${budgetMinutes} min + ${setupMinutes} min + ${callMinutes} min = ${total} min`);
  expect(workflow).toContain(`${budgetMinutes}-minute budget`);
  expect(workflow).toContain(`${callMinutes} minutes for the ${calls} bounded gh/git calls`);
  // Per call, 120 s caps stay: the budget is the overall bound, the cap is per call.
  expect(DOWNLOAD_TIMEOUT_MS).toBe(120_000);
});

it("tells whoever rolls a release back how to delete its tag, and what the pre-push hook does about it", () => {
  const contributing = readFileSync(new URL("../CONTRIBUTING.md", import.meta.url), "utf8");
  const section = contributing.slice(contributing.indexOf("### Releasing and rolling back"));
  expect(section).toContain("git push origin :refs/tags/vX.Y.Z");
  expect(section).toContain("git tag -d vX.Y.Z");
  expect(section).toContain(".githooks/pre-push");
  expect(section).toMatch(/does not object to this/);
  expect(section).toMatch(/already\s+exists/);
  expect(section).toMatch(/\*\*unverified:\*\*[\s\S]*immutable releases[\s\S]*tag ruleset/);
  // The claim is about the hook's code: it skips a deletion and never reads the remote tag.
  const hook = readFileSync(new URL("../.githooks/pre-push", import.meta.url), "utf8");
  expect(hook).toContain('[ "$local_sha" = "$zero" ] && continue');
  expect(hook).not.toMatch(/ls-remote|fetch|refs\/tags\/[^\n]*\$remote_sha/);
});

it("attaches checksums and SBOMs after every installer is published and before finalize", () => {
  const attest = workflow.slice(workflow.indexOf("\n  attest:"), workflow.indexOf("\n  verify:"));
  expect(attest).toContain("needs: [preflight, tests, prepare, release, sbom, publish]");
  expect(attest).toContain("ref: ${{ needs.preflight.outputs.commit }}");
  expect(attest).toContain("uses: sigstore/cosign-installer@881c63bd87e38389154debd8331404ce7ca8a3ab # v4.1.4");
  expect(attest).toContain("RELEASE_ATTEST_SUBJECTS_PATH: ${{ runner.temp }}/attest-subjects.sha256");
  expect(attest).toContain("run: bun scripts/release-state.mjs attest");
  expect(attest).toContain("uses: actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2");
  expect(attest).toContain("subject-checksums: ${{ runner.temp }}/attest-subjects.sha256");
  // sign-installers.yml stays focused on Tauri updater payloads without OIDC tokens.
  expect(signWorkflow).not.toContain("id-token:");
  expect(signWorkflow).not.toContain("attestations:");
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  expect(verify).toContain("needs: [preflight, tests, prepare, release, sign, headless-cli, headless-suite, sbom, publish, attest, sign-manifests]");
  expect(verify).toContain('if [ "${{ needs.attest.result }}" != "success" ]; then');
  expect(verify).toContain('if [ "${{ needs.sign-manifests.result }}" != "success" ]; then');

  const sign = job("sign-manifests");
  expect(sign).toContain("environment: release-signing");
  expect(writeGrants(sign)).toEqual([]);
  expect(sign).toContain("no-cache: true");
  expect(sign).toContain("TAURI_SIGNING_PRIVATE_KEY");
  expect(sign).toContain("GPG_PRIVATE_KEY");
  expect(sign).toContain("bun scripts/sign-manifest.mjs");
  expect(sign).toContain("Waylode_${version}_SHA256SUMS.txt.asc");
  expect(sign).toContain("docs/security/WAYLODE_RELEASE_GPG.asc");
  expect(verify).toContain("bun scripts/sign-manifest.mjs --verify");
  expect(verify).toContain("gpg --batch --verify \"$asc\" \"$sums\"");
});

it("makes the SBOMs in a read-only job and checks their digests before attest signs anything", () => {
  const sbom = job("sbom");
  const attest = job("attest");
  // Its own block, not the inherited default: the grant is stated and is read-only.
  expect(grantsAt(sbom, 4)).toEqual([]);
  expect(sbom).toContain("    permissions:\n      contents: read\n    outputs:\n");
  expect(holdsToken(sbom)).toBe(false);
  expect(sbom).toContain("uses: anchore/sbom-action@dfcb83b97731532d72be422cbc51ee64adb6fd56 # v0.24.4");
  expect(sbom).toContain("upload-artifact: false");
  expect(sbom).toContain("upload-release-assets: false");
  expect(sbom).toContain("run: bun install --frozen-lockfile --ignore-scripts");
  expect(sbom).toContain("cargo cyclonedx --manifest-path src-tauri/Cargo.toml");
  expect(sbom).toContain("git diff --exit-code -- src-tauri/Cargo.lock");
  // The SBOMs are made with this Bun: never one restored from a shared cache.
  expect(sbom.match(/uses: oven-sh\/setup-bun@/g)).toHaveLength(1);
  expect(sbom).toMatch(/^ {10}no-cache: true$/m);
  // The job that can write the release and sign runs none of those tools. It has
  // Bun, the runtime of release-state.mjs, and runs nothing else with it.
  const bunCalls = attest.replace(/^\s*#.*$/gm, "").match(/(?<![\w./:-])bun .*/g) ?? [];
  expect(bunCalls.length).toBeGreaterThan(0);
  for (const call of bunCalls) expect(call).toMatch(/^bun scripts\/release-state\.mjs /);
  expect(attest).not.toMatch(/bunx|rust-toolchain|install-action|cyclonedx|sbom-action/);

  // Handed over as an artifact publish cannot mistake for an installer, by exact name and digest.
  const uploaded = /uses: actions\/upload-artifact@[^\n]*\n {8}with:\n {10}name: ([^\n]+)\n/.exec(sbom)?.[1] ?? "";
  expect(uploaded).toBe("release-sboms");
  expect(uploaded.startsWith("release-assets-")).toBe(false);
  expect(sbom).toContain("if-no-files-found: error");
  expect(sbom).toContain("retention-days: 7");
  expect(attest).toContain(`          name: ${uploaded}\n          path: \${{ runner.temp }}/release-sboms\n`);
  expect(attest).toContain("RELEASE_SBOM_SPDX: ${{ runner.temp }}/release-sboms/sbom.spdx.json");
  expect(attest).toContain("RELEASE_SBOM_CARGO: ${{ runner.temp }}/release-sboms/sbom.cargo.cdx.json");
  const at = (text: string) => attest.indexOf(text);
  expect(at("- name: Download Staged SBOMs")).toBeGreaterThan(-1);
  expect(at("- name: Verify Staged SBOM Digests")).toBeGreaterThan(at("- name: Download Staged SBOMs"));
  expect(at("run: bun scripts/release-state.mjs attest")).toBeGreaterThan(at("- name: Verify Staged SBOM Digests"));
});

it.skipIf(process.platform !== "linux")("refuses an SBOM whose digest is missing or is not the one the sbom job reported", () => {
  const script = (block: string, name: string) => {
    const step = steps(block).find(text => text.includes(`- name: ${name}\n`)) ?? "";
    // Values reach the script through env, never pasted into its text.
    const body = step.slice(step.indexOf("        run: |\n") + "        run: |\n".length).split("\n\n      #")[0];
    expect(body, name).not.toContain("${{");
    return body.split("\n").map(line => line.slice(10)).join("\n");
  };
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-sbom-"));
  try {
    const run = (text: string, env: Record<string, string>) => spawnSync("bash", ["-c", text], { encoding: "utf8", env: { PATH: process.env.PATH ?? "", RUNNER_TEMP: dir, ...env } });
    writeFileSync(path.join(dir, "sbom.spdx.json"), "{}\n");
    writeFileSync(path.join(dir, "sbom.cargo.cdx.json"), "[]\n");
    const output = path.join(dir, "output");
    expect(run(script(job("sbom"), "Stage SBOMs"), { GITHUB_OUTPUT: output }).status).toBe(0);
    const reported = Object.fromEntries(readFileSync(output, "utf8").trim().split("\n").map(line => line.split("=")));
    const good = { SPDX_SHA256: reported.spdx_sha256, CARGO_SHA256: reported.cargo_sha256 };
    expect(good.SPDX_SHA256).toBe(createHash("sha256").update("{}\n").digest("hex"));
    expect(good.CARGO_SHA256).toBe(createHash("sha256").update("[]\n").digest("hex"));

    const verify = script(job("attest"), "Verify Staged SBOM Digests");
    expect(run(verify, good).status).toBe(0);
    expect(run(verify, { ...good, SPDX_SHA256: "" }).status).toBe(1);
    expect(run(verify, { ...good, CARGO_SHA256: "" }).status).toBe(1);
    writeFileSync(path.join(dir, "release-sboms", "sbom.cargo.cdx.json"), "[1]\n");
    const changed = run(verify, good);
    expect(changed.status).toBe(1);
    expect(changed.stdout).toContain("::error::sbom.cargo.cdx.json is not the file the sbom job made");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("gives the tests job headroom for the serial Rust suite and installs pinned devmap and manvi", () => {
  const preflight = job("tests");
  const timeout = Number(/timeout-minutes:\s*(\d+)/.exec(preflight)?.[1]);
  expect(timeout).toBeGreaterThanOrEqual(90);
  expect(preflight).toContain("cache-on-failure: true");
  expect(preflight).toContain("run: bun run check:vendor-edits");
  expect(preflight).toContain("run: bun run test:tz");
  const installDevmap = preflight.indexOf("- name: Install devmap");
  const strictSchema = preflight.indexOf("run: bun run check:vendor-schema\n");
  const installManvi = preflight.indexOf("- name: Install manvi");
  const rustTests = preflight.indexOf("- name: Rust Unit & Integration Tests");
  expect(installDevmap).toBeGreaterThan(-1);
  expect(strictSchema).toBeGreaterThan(installDevmap);
  expect(installManvi).toBeGreaterThan(-1);
  expect(rustTests).toBeGreaterThan(installDevmap);
  expect(rustTests).toBeGreaterThan(installManvi);
});

it("gives every build matrix leg its own limit, and each macOS compile one that fits a cold single-codegen-unit build", () => {
  // A shared 90-minute limit cancelled the v0.2.0-beta.2 macOS leg before its first
  // architecture pass finished; core run 47635513607 then took 189m05s for the two passes in one job.
  // The builds live in build-installers.yml, which release.yml and nightly.yml call.
  const release = buildJob("build");
  expect(release).toMatch(/^ {4}timeout-minutes: \$\{\{ matrix\.limit \}\}$/m);
  const entries = release.split(/^ {10}- platform: /m).slice(1);
  expect(entries.length).toBeGreaterThanOrEqual(4);
  const limits = new Map<string, number>();
  for (const entry of entries) {
    const platform = /^'([^']+)'/.exec(entry)?.[1] ?? "";
    const limit = Number(/^ {12}limit: (\d+)$/m.exec(entry)?.[1]);
    expect(platform, "matrix entry without a platform").not.toBe("");
    expect(Number.isInteger(limit) && limit > 0, `matrix leg ${platform} has no limit`).toBe(true);
    limits.set(platform, limit);
  }
  // The slowest of these four legs took 57m30s cold in run 47635513607 (57 minutes in
  // 47562712800); ci.yml's ARM bundle on Windows took 71 minutes in run 52030182307.
  const slowestOtherLegMinutes = 71;
  for (const [platform, limit] of limits) {
    expect(limit, `${platform} limit leaves under 25% over the slowest leg measured`).toBeGreaterThanOrEqual(Math.ceil(slowestOtherLegMinutes * 1.25));
    expect(limit, `${platform} limit exceeds the 360-minute hosted-job ceiling`).toBeLessThanOrEqual(360);
  }
  // Ceilings for builds nobody has timed as they are now: each Linux leg builds the
  // bundle and then the headless programs, and the Windows ones grew since.
  for (const [platform, least] of [["ubuntu-22.04", 300], ["ubuntu-22.04-arm", 300], ["windows-latest", 180], ["windows-11-arm", 180]] as const) {
    expect(limits.get(platform), platform).toBeGreaterThanOrEqual(least);
  }
  for (const name of ["headless-cli", "headless-suite"]) {
    expect(Number(/^ {4}timeout-minutes: (\d+)$/m.exec(job(name))?.[1]), name).toBeGreaterThanOrEqual(300);
    expect(job(name), name).toContain("sysctl vm.swapusage");
  }
  expect(buildJob("macos-arch")).toContain("sysctl vm.swapusage");
  // One architecture per job. Two probe runs (2026-12-06, macos-latest, Apple M1 (Virtual),
  // cold): the compile jobs took 116.6 and 98.2 minutes in 47675613703, and 88.9 and 94.8
  // in 47702893706.
  const archLimit = Number(/^ {4}timeout-minutes: (\d+)$/m.exec(buildJob("macos-arch"))?.[1]);
  expect(archLimit).toBeGreaterThanOrEqual(300);
  expect(archLimit).toBeLessThanOrEqual(360);
  for (const name of ["macos-frontend", "macos-bundle"]) {
    const limit = Number(/^ {4}timeout-minutes: (\d+)$/m.exec(buildJob(name))?.[1]);
    expect(limit, name).toBeGreaterThanOrEqual(15);
    expect(limit, name).toBeLessThanOrEqual(60);
  }
});

it("builds macOS for Apple silicon as one frontend, a compile that embeds it, and a bundle that compiles nothing", () => {
  // No release job builds, downloads or names anything for Intel Macs.
  for (const [name, source] of Object.entries({ workflow, buildWorkflow, signWorkflow, downloadAction })) {
    expect(source, name).not.toMatch(/x86_64-apple-darwin|universal-apple-darwin|macos-[a-z0-9-]*intel|_universal\./);
  }
  const conf = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  // What the compile jobs turn off. If the hook is renamed or moved, this is the reminder.
  expect(conf.build.beforeBuildCommand).toBe("bun run build");

  const frontend = buildJob("macos-frontend");
  expect(frontend).toContain("runs-on: macos-latest");
  expect(frontend.match(/^ {8}run: bun run build$/gm)).toHaveLength(1);
  expect(frontend).toContain("dist_sha256: ${{ steps.stage.outputs.sha256 }}");
  expect(frontend).toContain("name: macos-frontend-dist");

  const arch = buildJob("macos-arch");
  expect(arch).toContain("triple: [aarch64-apple-darwin]");
  expect(arch).toContain("targets: ${{ matrix.triple }}");
  expect(arch).not.toMatch(/bun run build$/m);
  expect(arch).toContain("DIST_SHA256: ${{ needs.macos-frontend.outputs.dist_sha256 }}");
  expect(arch).toContain('if [ -z "$DIST_SHA256" ] || [ "$got" != "$DIST_SHA256" ]; then');
  const compile = 'bun tauri build --target "$TRIPLE" --no-bundle --config \'{"build":{"beforeBuildCommand":""}}\' -- --locked';
  expect(arch).toContain(compile);
  // The frontend is unpacked and fingerprinted before the compile and compared after it.
  const order = ["- name: Unpack The Frontend", compile, "- name: Confirm The Build Did Not Rebuild The Frontend", "- name: Stage The Binaries"].map(step => arch.indexOf(step));
  expect(order.every(index => index > 0)).toBe(true);
  expect([...order].sort((a, b) => a - b)).toEqual(order);
  expect(arch).toContain('cmp -s "$RUNNER_TEMP/dist.before" "$RUNNER_TEMP/dist.after"');
  // Every declared binary is staged, each checked to be the one architecture.
  expect(arch).toContain('declaredBinaryNames(readFileSync("src-tauri/Cargo.toml", "utf8"))');
  expect(arch).toContain("if (archs !== expected) throw new Error");

  const bundle = buildJob("macos-bundle");
  expect(bundle).toContain("name: macos-bins-aarch64-apple-darwin\n");
  expect(bundle).toContain('if [ "$archs" != arm64 ]; then');
  expect(bundle).toContain("bun tauri bundle --target aarch64-apple-darwin");
  expect(bundle).not.toContain("tauri build");
  expect(bundle).toContain("bun scripts/check-release-assets.mjs --app src-tauri/target/aarch64-apple-darwin/release/bundle/macos/Waylode.app --arm64");
  expect(bundle).toContain("bun scripts/check-ptyd-release.mjs --binary src-tauri/target/aarch64-apple-darwin/release/waylode-ptyd");
  // The names are read from the upload steps, and each download asks for what
  // the job before it uploaded. sign and publish fetch the installers through
  // the download-release-assets action, each artifact by its exact name, and
  // only the bundle job's artifact is one of them: an intermediate artifact
  // named there would be signed and uploaded as if it were an installer.
  const uploaded = (name: string) => [...buildJob(name).matchAll(/uses: actions\/upload-artifact@[^\n]*\n {8}with:\n {10}name: ([^\n]+)\n/g)].map(match => match[1]);
  expect(uploaded("macos-frontend")).toEqual(["macos-frontend-dist"]);
  expect(uploaded("macos-arch")).toEqual(["macos-bins-${{ matrix.triple }}"]);
  expect(uploaded("macos-bundle")).toEqual(["release-assets-macos-latest"]);
  expect(arch).toContain(`          name: ${uploaded("macos-frontend")[0]}\n          path: \${{ runner.temp }}/frontend\n`);
  expect(uploaded("macos-arch")[0].startsWith("macos-bins-")).toBe(true);
  expect(job("publish")).toContain("uses: ./.github/actions/download-release-assets");
  expect(signWorkflow).toContain("uses: ./.github/actions/download-release-assets");
  const fetched = [...downloadAction.matchAll(/^ {8}name: ([^\n]+)$/gm)].map(match => match[1]);
  expect(fetched).toContain(uploaded("macos-bundle")[0]);
  expect(downloadAction).not.toMatch(/^ +pattern:/m);
  for (const name of [...uploaded("macos-frontend"), ...uploaded("macos-arch")]) {
    expect(name.startsWith("release-assets-")).toBe(false);
    expect(fetched.some(asked => asked.startsWith(name.split("$")[0]))).toBe(false);
  }
});

describe("publish recovers from a partial upload", () => {
  const version = "1.2.3-beta.1";
  const uploads = expectedUploadNames(version);
  const inline = /bun - <<'JS'\n([\s\S]*?)\n {10}JS\n/.exec(job("publish"))?.[1].replace(/^ {10}/gm, "") ?? "";

  type Reply = { status?: number; body?: string; signal?: boolean; leaves?: boolean };
  type Scenario = { assets?: { id: number; name: string }[]; posts?: Record<string, Reply[]>; deletes?: Record<string, Reply>; draft?: boolean };
  type Call = { method: string; target: string; prompt: string | null };

  /** Runs the step's own script against a fake `gh` that keeps the draft's assets in a file. */
  function publish(scenario: Scenario, script = inline) {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-publish-"));
    try {
      const assets = path.join(root, "assets");
      const bin = path.join(root, "bin");
      const stateFile = path.join(root, "state.json");
      mkdirSync(assets);
      mkdirSync(bin);
      for (const name of uploads) writeFileSync(path.join(assets, name), name);
      writeFileSync(stateFile, JSON.stringify({ assets: [], posts: {}, deletes: {}, draft: true, ...scenario, calls: [], next: 900 }));
      writeFileSync(path.join(bin, "gh"), `#!${process.execPath}
const fs = require("node:fs");
const file = ${JSON.stringify(stateFile)};
const state = JSON.parse(fs.readFileSync(file, "utf8"));
const args = process.argv.slice(2);
const at = args.indexOf("--method");
const method = at < 0 ? "GET" : args[at + 1];
const url = at < 0 ? args[1] : args[at + 2];
const name = decodeURIComponent(url.split("?name=")[1] ?? "");
const id = url.split("/").pop();
state.calls.push({ method, target: method === "POST" ? name : id, prompt: process.env.GH_PROMPT_DISABLED ?? null });
let reply = { status: 200 };
if (method === "GET") {
  reply.body = JSON.stringify({ draft: state.draft, assets: state.assets, upload_url: "https://uploads.github.com/repos/owner/repo/releases/42/assets{?name,label}" });
} else if (method === "DELETE") {
  reply = state.deletes[id] ?? { status: 204 };
  if (reply.status < 500) state.assets = state.assets.filter((asset) => String(asset.id) !== id);
} else {
  const taken = state.assets.some((asset) => asset.name === name);
  reply = state.posts[name]?.shift() ?? (taken ? { status: 422, body: '{"errors":[{"code":"already_exists"}]}' } : { status: 201 });
  if (!taken && (reply.status === 201 || reply.leaves)) state.assets.push({ id: state.next++, name });
}
fs.writeFileSync(file, JSON.stringify(state));
if (reply.signal) { process.kill(process.pid, "SIGTERM"); setInterval(() => {}, 1000); }
else {
  if (reply.status) fs.writeSync(1, "HTTP/2.0 " + reply.status + " X\\r\\nX-Fake: 1\\r\\n\\r\\n" + (reply.body ?? ""));
  process.exitCode = reply.status >= 200 && reply.status < 300 ? 0 : 1;
}
`);
      chmodSync(path.join(bin, "gh"), 0o755);
      const result = spawnSync(process.execPath, ["--input-type=module", "-"], {
        cwd: fileURLToPath(new URL("..", import.meta.url)),
        input: script,
        encoding: "utf8",
        timeout: 60_000,
        env: {
          ...process.env,
          PATH: `${bin}${path.delimiter}${process.env.PATH ?? ""}`,
          GH_REPO: "owner/repo",
          RELEASE_ID: "42",
          RELEASE_TAG: `v${version}`,
          ASSETS_DIR: assets,
        },
      });
      const state = JSON.parse(readFileSync(stateFile, "utf8")) as { calls: Call[]; assets: { id: number; name: string }[] };
      const targets = (method: string) => state.calls.filter((call) => call.method === method).map((call) => call.target);
      return { result, output: result.stdout + result.stderr, calls: state.calls, left: state.assets, targets };
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  it("bounds every gh call and fits all of them inside the job's own limit", () => {
    expect(inline.match(/spawnSync\(/g)).toHaveLength(1);
    expect(inline).toContain("timeout: Math.min(timeoutMs, remaining)");
    const ms = (name: string) => Number(new RegExp(`const ${name} = ([\\d_]+);`).exec(inline)?.[1].replaceAll("_", ""));
    expect(ms("API_TIMEOUT_MS")).toBeGreaterThan(0);
    expect(ms("UPLOAD_TIMEOUT_MS")).toBeGreaterThan(0);
    // Five minutes stay for the checkout, the downloads and the signature check.
    const jobMinutes = Number(/^ {4}timeout-minutes:\s*(\d+)/m.exec(job("publish"))?.[1]);
    expect(ms("UPLOAD_BUDGET_MS") / 60_000).toBeLessThanOrEqual(jobMinutes - 5);
  });

  // The fake gh is a POSIX executable script; the job itself runs on Linux only.
  describe.skipIf(process.platform === "win32")("against a fake gh", () => {
    it("clears what the failed attempt left on the draft, then uploads the whole set", () => {
      const run = publish({
        assets: [{ id: 101, name: uploads[0] }, { id: 102, name: uploads[1] }, { id: 103, name: "stale.txt" }],
        deletes: { 102: { status: 404 } },
      });
      expect(run.result.status, run.output).toBe(0);
      expect(run.targets("DELETE")).toEqual(["101", "102", "103"]);
      expect(run.left.map((asset) => asset.name)).toEqual(uploads);
      expect(run.calls.findIndex((call) => call.method === "POST")).toBeGreaterThan(run.calls.findLastIndex((call) => call.method === "DELETE"));
      expect(run.calls.every((call) => call.prompt === "1")).toBe(true);
    });

    // Starts a process for each of some thirty requests, which takes over five
    // seconds on a busy machine.
    it("retries a transient failure after removing that name's partial asset", { timeout: 30_000 }, () => {
      const transient: Reply[] = [{ status: 503, leaves: true }, { status: 429 }, { status: 408, leaves: true }, { leaves: true }, { signal: true, leaves: true }];
      const run = publish({
        posts: {
          ...Object.fromEntries(transient.map((reply, index) => [uploads[index], [reply]])),
          [uploads[5]]: [{ status: 422, body: '{"errors":[{"code":"already_exists"}]}', leaves: true }],
        },
      });
      expect(run.result.status, run.output).toBe(0);
      expect(run.left.map((asset) => asset.name)).toEqual(uploads);
      expect(run.targets("POST")).toHaveLength(uploads.length + 6);
      expect(run.targets("DELETE")).toHaveLength(5);
    });

    it("stops at once on a refusal, and after three attempts on a failure that lasts", () => {
      const refused = publish({ posts: { [uploads[0]]: [{ status: 422, body: '{"message":"Validation Failed"}' }] } });
      expect(refused.result.status).not.toBe(0);
      expect(refused.output).toContain("attempt 1 of 3, status=422");
      expect(refused.targets("POST")).toEqual([uploads[0]]);

      const lasting = publish({ posts: { [uploads[0]]: [{ status: 502 }, { status: 502 }, { status: 502 }] } });
      expect(lasting.result.status).not.toBe(0);
      expect(lasting.output).toContain("attempt 3 of 3, status=502");
      expect(lasting.targets("POST")).toHaveLength(3);
    });

    it("uploads nothing when the draft cannot be cleared, is already published, or the budget is spent", () => {
      const stuck = publish({ assets: [{ id: 301, name: uploads[0] }], deletes: { 301: { status: 500 } } });
      expect(stuck.output).toContain("Cannot delete release asset 301 (status=500");
      const published = publish({ draft: false, assets: [{ id: 301, name: uploads[0] }] });
      expect(published.output).toContain("Refusing upload: draft=false");
      expect(published.targets("DELETE")).toEqual([]);
      const spent = publish({}, inline.replace(/UPLOAD_BUDGET_MS = [\d_]+/, "UPLOAD_BUDGET_MS = 0"));
      expect(spent.output).toContain("Upload budget of 0 ms is spent");
      for (const run of [stuck, published, spent]) {
        expect(run.result.status).not.toBe(0);
        expect(run.targets("POST")).toEqual([]);
      }
    });

    it("merges desktop assets onto a headless-published release without clobbering published Linux musl archives", () => {
      const muslX64 = `waylode-suite-${version}-x86_64-unknown-linux-musl.tar.gz`;
      const muslArm64 = `waylode-suite-${version}-aarch64-unknown-linux-musl.tar.gz`;
      const sums = `Waylode_${version}_SHA256SUMS.txt`;
      const asc = `Waylode_${version}_SHA256SUMS.txt.asc`;
      const run = publish({
        draft: false,
        assets: [
          { id: 401, name: muslX64 },
          { id: 402, name: muslArm64 },
          { id: 403, name: sums },
          { id: 404, name: asc },
          { id: 405, name: "stale-desktop.tmp" },
        ],
      });
      expect(run.result.status, run.output).toBe(0);
      expect(run.targets("DELETE")).toEqual(["405"]);
      expect(run.targets("POST")).not.toContain(muslX64);
      expect(run.targets("POST")).not.toContain(muslArm64);
      expect(run.targets("POST")).toHaveLength(uploads.length - 2);
      const finalNames = run.left.map((asset) => asset.name);
      expect(finalNames).toContain(muslX64);
      expect(finalNames).toContain(muslArm64);
      expect(finalNames).toContain(sums);
      expect(finalNames).toContain(asc);
    });
  });
});

it("gives the tests job at least 150 minutes, more than 25% over the longest run measured", () => {
  // Release run 47562712800 (tag v0.2.0-beta.2): Pre-flight Checks took 99m57s against a
  // 120-minute limit, 17% headroom. Its Rust Unit & Integration Tests step alone took 68m38s.
  // Run 47635513607 took 85m48s. Those steps are the tests job now; the 9 seconds of
  // identity, version and changelog gates stayed in preflight.
  const preflight = job("tests");
  const limit = Number(/^ {4}timeout-minutes:\s*(\d+)/m.exec(preflight)?.[1]);
  const measuredMinutes = 99 + 57 / 60;
  expect(limit).toBeGreaterThanOrEqual(150);
  expect(limit).toBeGreaterThanOrEqual(Math.ceil(measuredMinutes * 1.25));
  expect(limit).toBeLessThanOrEqual(360);
});

it("never lets a manual dispatch write the Rust cache from a tagged commit it built", () => {
  // A workflow_dispatch run belongs to the default branch's cache scope, so a cache saved
  // while building an arbitrary tag would be restored by CI on main (CodeQL
  // actions/cache-poisoning/poisonable-step). Only a tag push, scoped to its own ref, saves.
  // The tests job is the only one left with a Rust cache: the installer builds hold none (next test).
  const steps = workflow.split("uses: Swatinem/rust-cache@").slice(1);
  expect(steps).toHaveLength(1);
  for (const step of steps) {
    const block = step.split("\n      - name:")[0];
    expect(block).toContain("save-if: ${{ github.event_name == 'push' }}");
  }
});

/**
 * Every step of a workflow that can restore a GitHub Actions cache. Only the
 * actions listed here are known to restore none, so an action that is new to the
 * file is a problem until someone has read whether it caches by default.
 */
function cacheRestoreProblems(yaml: string, jobs = jobNamesOf(yaml)): string[] {
  const noCacheActions = new Set([
    "actions/checkout", "actions/upload-artifact", "actions/download-artifact",
    "dtolnay/rust-toolchain", "tauri-apps/tauri-action", "./.github/actions/download-release-assets",
    "taiki-e/install-action", "sigstore/cosign-installer", "anchore/sbom-action", "actions/attest-build-provenance",
    "docker/login-action", "docker/metadata-action",
  ]);
  // Actions that cache unless an input says otherwise: the line each step must carry.
  const offByInput = new Map([
    ["oven-sh/setup-bun", "no-cache: true"],
    ["actions/setup-go", "cache: false"],
    ["docker/setup-qemu-action", "cache-image: false"],
    ["docker/setup-buildx-action", "cache-binary: false"],
  ]);
  // The layer cache is allowed to runs that publish nothing: empty on a `v*` tag.
  const offOnATag: Record<string, string> = {
    "cache-from": "${{ !startsWith(github.ref, 'refs/tags/v') && 'type=gha' || '' }}",
    "cache-to": "${{ !startsWith(github.ref, 'refs/tags/v') && 'type=gha,mode=max' || '' }}",
  };
  const problems: string[] = [];
  for (const name of jobs) {
    for (const step of jobIn(yaml, name).replace(/^\s*#.*$/gm, "").split(/\n(?= {6}- )/).slice(1)) {
      const label = `${name} / ${/- name: (.+)/.exec(step)?.[1] ?? "unnamed step"}`;
      const action = /^\s+(?:- )?uses: ([^@\s]+)/m.exec(step)?.[1];
      const required = action === undefined ? undefined : offByInput.get(action);
      if (action === "docker/build-push-action") {
        for (const [, key, value] of step.matchAll(/^ {10}(cache-from|cache-to): *(.*)$/gm)) {
          if (value !== offOnATag[key]) problems.push(`${label}: ${key} is used on a tag`);
        }
      } else if (required !== undefined) {
        if (!step.split("\n").includes(`          ${required}`)) problems.push(`${label}: ${action} without ${required}`);
      } else if (action !== undefined && !noCacheActions.has(action)) {
        problems.push(`${label}: ${action} is not known to restore no cache`);
      }
      if (/^ {10}(?:cache|package-manager-cache): (?!false$)/m.test(step)) problems.push(`${label}: turns a cache on`);
    }
  }
  return problems;
}

it("restores no cache into an installer build", () => {
  // Any job that runs on main can write a cache entry, and tag pushes, dispatches and nightlies
  // read main's entries. One restored here would be compiled into installers that are then signed.
  expect(buildJobNames).toEqual(["build", "macos-frontend", "macos-arch", "macos-bundle"]);
  expect(cacheRestoreProblems(buildWorkflow)).toEqual([]);
  expect(buildWorkflow.match(/uses: oven-sh\/setup-bun@/g)).toHaveLength(4);
  const manifest = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")) as { packageManager?: string; devEngines?: unknown };
  expect(manifest.packageManager).toMatch(/^bun@/);
  expect(manifest.devEngines).toBeUndefined();

  // The check itself: each way a cache could come back is reported, in the job it came back to.
  const withStep = (step: string) => buildWorkflow.replace("      - name: Setup Bun\n", `${step}      - name: Setup Bun\n`);
  expect(cacheRestoreProblems(withStep("      - name: Rust Cache\n        uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2\n")))
    .toEqual(["build / Rust Cache: Swatinem/rust-cache is not known to restore no cache"]);
  expect(cacheRestoreProblems(withStep("      - uses: actions/cache/restore@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0\n")))
    .toEqual(["build / unnamed step: actions/cache/restore is not known to restore no cache"]);
  expect(cacheRestoreProblems(buildWorkflow.replace("          no-cache: true\n", ""))).toEqual(["build / Setup Bun: oven-sh/setup-bun without no-cache: true"]);
  expect(cacheRestoreProblems(buildWorkflow.replace("          no-cache: true\n", "          no-cache: false\n"))).toEqual(["build / Setup Bun: oven-sh/setup-bun without no-cache: true"]);
  expect(cacheRestoreProblems(withStep("      - name: Setup Node.js\n        uses: actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce # v7\n        with:\n          cache: npm\n")))
    .toEqual(["build / Setup Node.js: actions/setup-node is not known to restore no cache", "build / Setup Node.js: turns a cache on"]);
});

it("restores no cache into any job that builds, attests or publishes what is released", () => {
  const read = (path: string) => readFileSync(new URL(`../.github/${path}`, import.meta.url), "utf8");
  const headless = read("workflows/headless-release.yml");
  // preflight and tests build nothing that is published. Every other job of release.yml is held,
  // a new one included.
  const releaseJobs = jobNamesOf(workflow).filter((name) => name !== "preflight" && name !== "tests");
  expect(releaseJobs).toEqual(expect.arrayContaining(["headless-cli", "headless-suite", "publish", "attest", "sign-manifests"]));
  expect(cacheRestoreProblems(workflow, releaseJobs)).toEqual([]);
  expect(cacheRestoreProblems(headless)).toEqual([]);
  // The job names are pinned too: a file in which none was found would report no problem.
  for (const [file, jobs] of Object.entries({
    "sign-installers.yml": ["sign-macos", "sign-windows", "sign"],
    "nightly.yml": ["plan", "tag", "build", "sign", "publish", "manifests", "cleanup", "prune"],
    "channel-manifests.yml": ["publish"],
    "publish-homebrew.yml": ["verify", "publish"],
  })) {
    expect(jobNamesOf(read(`workflows/${file}`)), file).toEqual(jobs);
    expect(cacheRestoreProblems(read(`workflows/${file}`)), file).toEqual([]);
  }
  // The local action those jobs use does nothing but download this run's artifacts.
  const local = read("actions/download-release-assets/action.yml").match(/uses: [^@\s]+/g) ?? [];
  expect(new Set(local)).toEqual(new Set(["uses: actions/download-artifact"]));

  // The check itself: each cache that could come back is reported.
  const problemsAfter = (yaml: string, from: string, to: string, jobs?: string[]) => {
    expect(yaml).toContain(from);
    return cacheRestoreProblems(yaml.replace(from, to), jobs);
  };
  const image = "oci-image / Build and push multi-arch headless OCI image";
  expect(problemsAfter(headless, "          labels: ${{ steps.meta.outputs.labels }}\n", "          labels: ${{ steps.meta.outputs.labels }}\n          cache-from: type=gha\n"))
    .toEqual([`${image}: cache-from is used on a tag`]);
  expect(problemsAfter(headless, "          labels: ${{ steps.meta.outputs.labels }}\n", "          labels: ${{ steps.meta.outputs.labels }}\n          cache-to: type=gha,mode=max\n"))
    .toEqual([`${image}: cache-to is used on a tag`]);
  expect(problemsAfter(headless, "          cache-image: false\n", ""))
    .toEqual(["oci-image / Set up QEMU: docker/setup-qemu-action without cache-image: false"]);
  expect(problemsAfter(headless, "          cache-binary: false\n", ""))
    .toEqual(["oci-image / Set up Docker Buildx: docker/setup-buildx-action without cache-binary: false"]);
  expect(problemsAfter(read("workflows/sign-installers.yml"), "          no-cache: true\n", ""))
    .toEqual(["sign-macos / Setup Bun: oven-sh/setup-bun without no-cache: true"]);
  const suite = jobIn(workflow, "headless-suite");
  expect(cacheRestoreProblems(workflow.replace(suite, suite.replace("cache: false", "cache: true")), releaseJobs))
    .toEqual(expect.arrayContaining([expect.stringMatching(/^headless-suite \/ .*actions\/setup-go without cache: false$/)]));
  const cli = jobIn(workflow, "headless-cli");
  const cached = cli.replace("    steps:\n", "    steps:\n      - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2\n");
  expect(cacheRestoreProblems(workflow.replace(cli, cached), releaseJobs))
    .toEqual(["headless-cli / unnamed step: Swatinem/rust-cache is not known to restore no cache"]);
});

it("verifies per-leg installer names, macOS app bundle integrity, and release waylode-ptyd symbols", () => {
  const prepare = workflow.slice(workflow.indexOf("\n  prepare:"), workflow.indexOf("\n  release:"));
  const prepareTimeout = Number(/timeout-minutes:\s*(\d+)/.exec(prepare)?.[1]);
  expect(prepareTimeout).toBeGreaterThanOrEqual(10);
  const release = buildJob("build");
  expect(release).toContain("bun scripts/check-release-assets.mjs --bundles");
  expect(buildJob("macos-bundle")).toContain("bun scripts/check-release-assets.mjs --app src-tauri/target/aarch64-apple-darwin/release/bundle/macos/Waylode.app --arm64");
  expect(release).toContain("bun scripts/check-ptyd-release.mjs --binary src-tauri/target/release/waylode-ptyd");
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  expect(verify).toContain("needs.preflight.result");
  expect(verify).toContain("needs.prepare.result");
  expect(stateScript).toContain("verifyChecksumsMetadata(release)");
  expect(stateScript).toContain("verifyChecksumsManifest(");
});

it("builds, verifies, and stages the headless Linux bundle on Linux legs without altering desktop outputs", () => {
  const build = buildJob("build");
  expect(build).toContain("Build and Verify Headless Linux Bundle");
  expect(build).toContain("--no-default-features");
  expect(build).toContain("--bin waylode-hook --bin waylode-mcp --bin wayloded --bin waylode-ptyd --bin waylode-rustc");
  expect(build).toContain("--target-dir src-tauri/target-headless");
  expect(build).toContain('"--headless-bundle"');
  expect(build).toContain('endsWith("_headless.tar.gz")');
});

it("resolves the Windows signing mode once and passes it to every later job that verifies signatures", () => {
  // Unset keeps today's behaviour; only the declared value "unsigned" swaps the flag, and any other value fails closed.
  expect(signWorkflow).toContain("windows_authenticode:\n        description:");
  expect(signWorkflow).toContain("value: ${{ jobs.sign-windows.outputs.windows_authenticode }}");
  const windows = jobIn(signWorkflow, "sign-windows");
  expect(windows).toContain("WINDOWS_AUTHENTICODE: ${{ vars.WINDOWS_AUTHENTICODE }}");
  expect(windows).toContain("windows_authenticode: ${{ steps.mode.outputs.mode }}");
  expect(windows).toContain("must be unset or 'unsigned'");
  expect(windows).toMatch(/name: Authenticode Sign Windows Installers\n\s+if: \$\{\{ steps\.mode\.outputs\.mode != 'unsigned' \}\}/);
  expect(windows).toContain("--scope windows --windows-declared-unsigned");
  for (const text of [jobIn(signWorkflow, "sign"), job("publish")]) {
    expect(text).toContain("needs.sign" + (text === job("publish") ? "" : "-windows") + ".outputs.windows_authenticode");
    expect(text).toContain("\"\") windows_flag=--require-authenticode ;;");
    expect(text).toContain("unsigned) windows_flag=--windows-declared-unsigned ;;");
    expect(text).toContain("Unknown Windows signing mode");
  }
  expect(job("verify")).toContain("RELEASE_WINDOWS_AUTHENTICODE: ${{ needs.sign.outputs.windows_authenticode }}");
  expect(stateScript).toContain("process.env.RELEASE_WINDOWS_AUTHENTICODE");
});

it("applies the declared Windows signing mode to the nightly channel too", () => {
  const nightly = readFileSync(new URL("../.github/workflows/nightly.yml", import.meta.url), "utf8");
  const publish = jobIn(nightly, "publish");
  expect(publish).toMatch(/needs: \[[^\]]*\bsign\b[^\]]*\]/);
  expect(publish).toContain("WINDOWS_AUTHENTICODE: ${{ needs.sign.outputs.windows_authenticode }}");
  expect(publish).toContain("\"\") windows_flag=--require-authenticode ;;");
  expect(publish).toContain("unsigned) windows_flag=--windows-declared-unsigned ;;");
  expect(publish).toContain("Unknown Windows signing mode");
});

it("notarizes macOS through one function, preferring the API key and failing closed on a partial set", () => {
  const macos = jobIn(signWorkflow, "sign-macos");
  expect(macos.match(/xcrun notarytool submit/g)).toHaveLength(2); // the two branches of notarize()
  expect(macos.match(/^\s+notarize "/gm)).toHaveLength(3);
  expect(macos).toContain("--key \"$API_KEY_PATH\" --key-id \"$APPLE_API_KEY_ID\" --issuer \"$APPLE_API_ISSUER\"");
  expect(macos).toContain("(umask 077;");
  expect(macos).toContain("rm -f \"$CERT_P12\" \"$INSTALLER_P12\" \"$API_KEY_PATH\"");
  expect(macos).toContain("Partial App Store Connect API key set");
  expect(macos).toContain("No complete notarization credentials");
  expect(macos).toContain("APPLE_INSTALLER_CERTIFICATE_PASSWORD is missing");
  // The Apple ID triple is no longer unconditionally required.
  expect(macos).not.toContain("APPLE_SIGNING_IDENTITY APPLE_ID");
});

it("pins the updater public key (key id 134CAE792A6B5409)", () => {
  const conf = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  expect(conf.plugins.updater.pubkey).toBe("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDEzNENBRTc5MkE2QjU0MDkKUldRSlZHc3FlYTVNRStGdXNYNWEvT29pTTR1cGs0ampKWHRrVzlYOFZ6QnM3UFR6bExqM3ZnL2gK");
});

describe("the public keys for signed helper downloads", () => {
  const VARIABLE = "${{ vars.WAYLODE_SIDECAR_VERIFYING_KEYS }}";
  type Step = { job: string; name: string; run: string; uses: string; env: string | undefined };
  const stepsOf = (workflowText: string): Step[] => {
    const at = (node: unknown, key: string) => (node instanceof Map ? node.get(key) : undefined);
    const text = (node: unknown) => (node as { value?: string } | undefined)?.value;
    const jobs = at(parseWorkflowYaml(workflowText), "jobs");
    if (!(jobs instanceof Map)) throw new Error("no jobs");
    return [...jobs].flatMap(([id, block]) => {
      const steps = at(block, "steps");
      return (Array.isArray(steps) ? steps : []).map((step) => ({
        job: String(id),
        name: (text(at(step, "name")) ?? "").trim(),
        run: text(at(step, "run")) ?? "",
        uses: (text(at(step, "uses")) ?? "").trim(),
        env: text(at(at(step, "env"), "WAYLODE_SIDECAR_VERIFYING_KEYS")),
      }));
    });
  };

  it("are decided about once, before any build, by the script that lets a release without them go on", () => {
    // Both callers of build-installers.yml, each in a job its builds wait for.
    for (const [text, job] of [[workflow, "preflight"], [nightlyWorkflow, "tag"]] as const) {
      expect(stepsOf(text).filter((step) => step.run.includes("sidecar-verifying-keys.mjs"))).toEqual([
        expect.objectContaining({ job, run: "bun scripts/sidecar-verifying-keys.mjs", env: VARIABLE }),
      ]);
    }
    expect(needsIn(jobIn(nightlyWorkflow, "build"))).toContain("tag");
    // Everything that compiles for the release waits for that job.
    for (const name of ["release", "headless-cli", "headless-suite"]) expect(needs(name), name).toContain("preflight");
  });

  it("reach every step that compiles Waylode for a release, and the tests that check what was compiled in", () => {
    const compiles = ({ run, uses }: Step) =>
      uses.startsWith("tauri-apps/tauri-action@") ||
      /\bbun tauri build\b/.test(run) ||
      /\bcargo (?:build|rustc|install)\b[^\n]*\s(?:src-tauri|crates)\//.test(run);
    const steps = [...stepsOf(workflow), ...stepsOf(buildWorkflow)].filter(compiles);
    expect(steps.map((step) => step.job).sort()).toEqual(["build", "build", "headless-cli", "headless-suite", "macos-arch"]);
    for (const step of steps) expect(step.env, `${step.job}: ${step.name}`).toBe(VARIABLE);

    const tests = stepsOf(workflow).filter((step) => step.name === "Rust Unit & Integration Tests");
    expect(tests.map((step) => step.env)).toEqual([VARIABLE]);
  });

  // headless-release.yml is not among them: none of the programs in that image installs helpers.
  it("are given to no workflow that a pull request starts, and the private key to none at all", () => {
    const dir = new URL("../.github/workflows/", import.meta.url);
    const texts = readdirSync(dir)
      .filter((name) => /\.ya?ml$/.test(name))
      .map((name) => [name, readFileSync(new URL(name, dir), "utf8")] as const);
    const named = texts.filter(([, text]) => text.includes("WAYLODE_SIDECAR_VERIFYING_KEYS")).map(([name]) => name);
    expect(named.sort()).toEqual(["build-installers.yml", "nightly.yml", "release.yml", "sync-release-train.yml"]);
    for (const [name, text] of texts) {
      if (named.includes(name)) expect(text, name).not.toMatch(/^ {2}pull_request(?:_target)?:/m);
      expect(text, name).not.toContain("WAYLODE_RELEASE_MANIFEST_SIGNING_KEY");
    }
  });

  // The step runs in bash on Linux; on Windows `bash` can be the WSL launcher.
  it.skipIf(process.platform === "win32")("pin an upstream release's helpers only after its signed manifest was checked", () => {
    const [sync] = stepsOf(readFileSync(new URL("../.github/workflows/sync-release-train.yml", import.meta.url), "utf8"))
      .filter((step) => step.run.includes("sync-sidecar-manifest.mjs"));
    expect(sync.env).toBe(VARIABLE);
    const block = sync.run.slice(sync.run.indexOf('if [[ "$UPSTREAM_REPO" == "DevCouncil"'), sync.run.indexOf("bun scripts/gen-docs.mjs\n"));
    const run = (repo: string, keys: string, exit = 0) =>
      spawnSync("bash", ["-c", `set -euo pipefail\nbun() { echo "bun $*"; return ${exit}; }\n${block}\necho went on`], {
        encoding: "utf8",
        env: { PATH: process.env.PATH, UPSTREAM_REPO: repo, UPSTREAM_TAG: "v1.2.3", WAYLODE_SIDECAR_VERIFYING_KEYS: keys },
      });
    const without = run("DevCouncil", " ");
    expect(without.stdout).toMatch(/^::warning::.*were not checked and are not pinned/);
    expect(without.stdout).not.toContain("bun ");
    expect(without.stdout).toContain("went on");
    expect(run("DevCouncil", "a=b").stdout).toContain("bun scripts/sync-sidecar-manifest.mjs --devmap-tag v1.2.3\nbun scripts/sync-sidecar-manifest.mjs --check\n");
    expect(run("Manvi", "a=b").stdout).toContain("bun scripts/sync-sidecar-manifest.mjs --manvi-tag v1.2.3\nbun scripts/sync-sidecar-manifest.mjs --check\n");
    expect(run("Jarvis", "a=b").stdout).toBe("went on\n");
    const refused = run("Manvi", "a=b", 1);
    expect(refused.status).toBe(1);
    expect(refused.stdout).not.toContain("went on");
  });
});

// In bash's double quotes `\$` is a dollar sign and nothing more, so `\${ASSET}`
// reached PowerShell unexpanded and the zip landed beside the folder.
it.skipIf(process.platform === "win32")("writes every zip inside the folder that is uploaded", () => {
  const dir = new URL("../.github/workflows/", import.meta.url);
  const lines = readdirSync(dir)
    .filter((name) => name.endsWith(".yml"))
    .flatMap((name) => readFileSync(new URL(name, dir), "utf8").split("\n"))
    .filter((line) => !/^\s*#/.test(line) && line.includes("Compress-Archive"));
  expect(lines.length).toBeGreaterThanOrEqual(2);
  for (const line of lines) {
    const ran = spawnSync("bash", ["-c", `powershell() { printf '%s' "$3"; }\n${line.trim()}`], {
      encoding: "utf8",
      env: { PATH: process.env.PATH, STAGE_DIR: "S", OUT_DIR: "O", ASSET: "a.zip" },
    });
    expect(ran.stdout, line.trim()).toBe("Compress-Archive -Path 'S\\*' -DestinationPath 'O\\a.zip' -Force");
  }
});

it("builds the suite's Go programs before any of its Rust builds", () => {
  const suite = job("headless-suite");
  const firstRust = suite.indexOf("cargo build");
  for (const program of ["./cmd/devcouncil", "./cmd/manvi", "./cmd/anthropic-account", "./cmd/manvi-proxy-bridge"]) {
    const at = suite.indexOf(`go build -o`, suite.indexOf("- name: Build Go Programs"));
    expect(at, program).toBeGreaterThan(0);
    expect(suite.indexOf(`${program})`), program).toBeGreaterThan(0);
    expect(suite.indexOf(`${program})`), program).toBeLessThan(firstRust);
  }
});
