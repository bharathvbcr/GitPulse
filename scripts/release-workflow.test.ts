import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { expectedAssetNames, supplementNames } from "./check-release-assets.mjs";
import { parseWorkflowYaml } from "./check-workflows.mjs";
import { BUNDLE_CHECK_BUDGET_MS, COMMAND_TIMEOUT_MS, DOWNLOAD_TIMEOUT_MS, formatChecksumsManifest, runReleaseStage, type Runner } from "./release-state.mjs";

const stateScript = readFileSync(new URL("./release-state.mjs", import.meta.url), "utf8");
const workflow = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");

const jobsSection = workflow.slice(workflow.indexOf("\njobs:\n"));
/** Job ids in file order. */
const jobNames = [...jobsSection.matchAll(/\n {2}([a-z][a-z0-9_-]*):\n/g)].map(match => match[1]);
/** One job's block: from its key up to the next job's key, or the end of the file. */
function job(name: string): string {
  const start = jobsSection.indexOf(`\n  ${name}:\n`);
  if (start < 0) return "";
  const rest = jobsSection.slice(start + 1);
  const next = rest.search(/\n {2}[a-z][a-z0-9_-]*:\n/);
  return next < 0 ? rest : rest.slice(0, next + 1);
}
/** The job ids a job waits for. */
const needs = (name: string) => /^ {4}needs: \[([^\]]*)\]$/m.exec(job(name))?.[1].split(",").map(id => id.trim()) ?? [];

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
    const frontendTests = job("tests-frontend");
    expect(frontendTests).toContain("run: bun run check:ipc");
    expect(frontendTests).toContain("run: bun run check:types");
    expect(frontendTests).toContain("run: bun run check:brand-assets");
    const parsed = parseWorkflowYaml(workflow);
    const parsedJobs = parsed instanceof Map ? parsed.get("jobs") : undefined;
    const parsedTests = parsedJobs instanceof Map ? parsedJobs.get("tests-frontend") : undefined;
    const parsedTestSteps = parsedTests instanceof Map ? parsedTests.get("steps") : undefined;
    const activeTestRuns = Array.isArray(parsedTestSteps)
      ? parsedTestSteps.flatMap((step) => {
          if (!(step instanceof Map)) return [];
          const run = step.get("run");
          return run && !Array.isArray(run) && !(run instanceof Map) && run.kind === "scalar" ? [run.value.trim()] : [];
        })
      : [];
    expect(activeTestRuns).toContain("bun run design:gate");
    expect(activeTestRuns.indexOf("bun run design:gate")).toBeLessThan(activeTestRuns.indexOf("bun run check"));
    const rustExtras = job("tests-rust-extras");
    expect(rustExtras).toContain("run: bun run check:rust-crates:fmt");
    expect(rustExtras).toContain("run: bun run check:rust-crates:clippy");
    expect(rustExtras).toContain("run: bun run check:rust-crates:test");
    const rustShards = job("tests-rust");
    expect(rustShards).toContain("cargo nextest run --manifest-path src-tauri/Cargo.toml --locked --profile ci --no-fail-fast --partition hash:${{ matrix.shard }}/3");
    const complete = job("tests-complete");
    expect(complete).toContain("node scripts/check-shard-coverage.mjs --list shards/list-linux/nextest-list.json --shards 3");
    expect(complete).not.toMatch(/^ {4}if:/m);
    // The version and changelog gates are all of preflight, the job every other
    // job needs: a wrong version stops the run before ci-provenance, builds, or tests start.
    const preflight = job("preflight");
    expect(preflight).toContain("run: bun run check:release");
    expect(preflight).toContain("run: bun run release:notes");
    expect(preflight).not.toContain("apt-get");
    expect(preflight).not.toMatch(/\bcargo /);
    expect(preflight).not.toContain("bun install");
  });

  it("gates builds and sharded tests on read-only ci-provenance and lets no job write before tests-complete passes", () => {
    expect(jobNames).toEqual([
      "preflight",
      "ci-provenance",
      "tests-frontend",
      "tests-rust",
      "tests-rust-extras",
      "tests-complete",
      "prepare",
      "release",
      "windows-release",
      "macos-frontend",
      "macos-arch",
      "macos-bundle",
      "cli-linux",
      "sbom",
      "publish",
      "attest",
      "provenance",
      "sign",
      "verify-macos",
      "verify",
    ]);
    expect(needs("preflight")).toEqual([]);
    expect(needs("ci-provenance")).toEqual(["preflight"]);
    expect(needs("tests-frontend")).toEqual(["preflight", "ci-provenance"]);
    expect(needs("tests-rust")).toEqual(["preflight", "ci-provenance"]);
    expect(needs("tests-rust-extras")).toEqual(["preflight", "ci-provenance"]);
    expect(needs("tests-complete")).toEqual(["preflight", "ci-provenance", "tests-frontend", "tests-rust", "tests-rust-extras"]);
    expect(needs("release")).toEqual(["preflight", "ci-provenance"]);
    expect(needs("windows-release")).toEqual(["preflight", "ci-provenance", "tests-complete"]);
    expect(needs("macos-frontend")).toEqual(["preflight", "ci-provenance"]);
    expect(needs("macos-arch")).toEqual(["preflight", "macos-frontend"]);
    expect(needs("macos-bundle")).toEqual(["preflight", "ci-provenance", "tests-complete", "macos-arch"]);
    expect(needs("cli-linux")).toEqual(["preflight", "ci-provenance"]);
    expect(needs("sbom")).toEqual(["preflight"]);
    expect(needs("prepare")).toEqual(["preflight", "ci-provenance", "tests-complete"]);

    // ci-provenance is strictly read-only (contents: read, actions: read) and runs release-state.mjs ready.
    const ciProvenance = job("ci-provenance");
    expect(writeGrants(ciProvenance)).toEqual([]);
    expect(ciProvenance).toContain("contents: read");
    expect(ciProvenance).toContain("actions: read");
    expect(ciProvenance).toContain("run: node scripts/release-state.mjs ready");

    // The workflow default is read-only, so a job with no permissions block cannot write.
    expect(workflowWriteGrants(workflow)).toEqual([]);
    for (const name of jobNames) {
      if (needs(name).includes("tests-complete")) continue;
      // preflight, ci-provenance, sbom, the sharded tests, and the unsigned compile jobs: strictly read-only.
      const block = job(name);
      expect(writeGrants(block), `${name} can write but does not wait for tests-complete`).toEqual([]);
      if (name !== "ci-provenance") {
        expect(holdsToken(block), `${name} holds a token but does not wait for tests-complete`).toBe(false);
      }
    }
    // Only the Windows signing legs receive `id-token: write`; macos-bundle stays `contents: read`.
    expect(writeGrants(job("windows-release"))).toEqual(["id-token: write"]);
    expect(writeGrants(job("macos-bundle"))).toEqual([]);
    for (const name of ["prepare", "publish", "attest", "verify"]) {
      expect(writeGrants(job(name)), name).toEqual(["contents: write"]);
      expect(needs(name), name).toContain("preflight");
      expect(needs(name), name).toContain("ci-provenance");
      expect(needs(name), name).toContain("tests-complete");
    }
    // `provenance` is isolated: it holds OIDC + attestations write grants and
    // never holds `contents: write`, `bun install`, or third-party SBOM tools.
    const provenance = job("provenance");
    expect(needs("provenance")).toEqual(["preflight", "ci-provenance", "tests-complete", "prepare", "release", "windows-release", "macos-bundle", "publish", "attest"]);
    expect(writeGrants(provenance)).toEqual(["id-token: write", "attestations: write"]);
    expect(provenance).toContain("contents: read");
    expect(provenance).not.toContain("contents: write");
    expect(provenance).not.toContain("bun install");
    expect(provenance).not.toContain("anchore/sbom-action");
    expect(provenance).not.toContain("cargo cyclonedx");
    // `attest` never holds OIDC or attestations write grants.
    const attestJob = job("attest");
    expect(attestJob).not.toContain("id-token: write");
    expect(attestJob).not.toContain("attestations: write");
    expect(writeGrants(job("sign")), "sign").toEqual(["contents: write", "id-token: write"]);
    expect(needs("sign"), "sign").toEqual(["preflight", "ci-provenance", "tests-complete", "prepare", "release", "windows-release", "publish", "attest"]);
    expect(job("sign")).not.toContain("bun install");
    expect(job("sign")).not.toContain("anchore/sbom-action");
    expect(job("sign")).not.toContain("cargo cyclonedx");
    // Tag-time test jobs, the Linux build matrix, the SBOM job and the macOS jobs
    // check out by tag and compare against preflight's commit first.
    const tagCheckoutJobs = ["tests-frontend", "tests-rust", "tests-rust-extras", "tests-complete", "release", "macos-frontend", "macos-arch", "macos-bundle", "cli-linux", "sbom"];
    for (const name of tagCheckoutJobs) {
      const block = job(name);
      expect(block, name).not.toContain("ref: ${{ needs.preflight.outputs.commit }}");
      // The comparison is the step right after the checkout: nothing from the checkout runs before it.
      expect(pinsCheckoutFirst(block), name).toBe(true);
    }
    // Any other job that checks out the tag by name has to carry the same
    // comparison; only preflight, which resolves the commit, is exempt.
    for (const name of jobNames.filter((id) => id !== "preflight")) {
      if (!job(name).includes("ref: refs/tags/${{ env.RELEASE_TAG }}")) continue;
      expect(tagCheckoutJobs, name).toContain(name);
      expect(pinsCheckoutFirst(job(name)), name).toBe(true);
    }
    const verify = job("verify");
    expect(verify).toContain("if: always()");
    expect(verify).toContain('if [ "${{ needs.ci-provenance.result }}" != "success" ]; then');
    expect(verify).toContain('needs.tests-complete.result }}" != "success"');
    // After a failed test shard, "Re-run failed jobs" publishes the installers the
    // first attempt built. They have to outlive more than a day for that.
    expect(job("release")).toContain("retention-days: 7");
    expect(job("windows-release")).toContain("retention-days: 7");
    expect(job("macos-bundle")).toContain("retention-days: 7");
    expect(job("cli-linux")).toContain("retention-days: 7");
    expect(job("sbom")).toContain("retention-days: 7");
    // publish and verify wait for the Linux, Windows, and macOS jobs and the Linux CLI tarballs.
    expect(needs("publish")).toEqual(["preflight", "ci-provenance", "tests-complete", "prepare", "release", "windows-release", "macos-bundle", "cli-linux"]);
    for (const name of ["ci-provenance", "tests-frontend", "tests-rust", "tests-rust-extras", "tests-complete", "release", "windows-release", "macos-frontend", "macos-arch", "macos-bundle", "cli-linux", "sbom", "publish", "attest", "provenance", "sign", "verify-macos"]) {
      expect(needs("verify"), name).toContain(name);
      expect(verify, name).toContain(`needs.${name}.result }}" != "success"`);
    }
    expect(writeGrants(job("verify-macos"))).toEqual([]);
    expect(needs("verify-macos")).toContain("attest");
    expect(needs("verify-macos")).toContain("tests-complete");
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
    expect(workflow).toContain("uploadUpdaterJson: false");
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
  expect(workflow).toContain("node scripts/release-state.mjs prepare");
  expect(stateScript).toContain("releases?per_page=100");
  expect(workflow).toContain("node scripts/release-state.mjs check");
  expect(workflow).toContain("node scripts/release-state.mjs finalize");
});

it("keeps compile jobs contents:read without tauri-action upload tokens and uploads into the prepared release id in publish", () => {
  const release = workflow.slice(workflow.indexOf("\n  release:"), workflow.indexOf("\n  publish:"));
  expect(release).toContain("contents: read");
  expect(release).not.toContain("contents: write");
  expect(release).not.toContain("GITHUB_TOKEN");
  expect(release).not.toContain("releaseId:");
  expect(release).not.toMatch(/^\s+tagName:/m);
  expect(release).not.toMatch(/^\s+releaseCommitish:/m);
  expect(release).toContain("uploadUpdaterJson: false");

  const publish = workflow.slice(workflow.indexOf("\n  publish:"), workflow.indexOf("\n  attest:"));
  expect(publish).toContain("needs: [preflight, ci-provenance, tests-complete, prepare, release, windows-release, macos-bundle, cli-linux]");
  expect(publish).toContain("contents: write");
  expect(publish).toContain("RELEASE_ID: ${{ needs.prepare.outputs.release_id }}");
  expect(publish).toContain("node scripts/release-state.mjs check");
  expect(publish).toContain("run: node scripts/release-state.mjs publish");
  expect(publish).not.toContain("node --input-type=module");
  expect(publish).not.toMatch(/^\s+tagName:/m);
  expect(publish).not.toMatch(/^\s+releaseCommitish:/m);
});

it("runs the macOS universal build through the package tauri script so PATH shims are reached", () => {
  // tauri-action finds bun.lock and runs `bun tauri`, which resolves to the
  // package.json tauri script, only when the action does not set tauriScript. That script is scripts/tauri.mjs,
  // which prepends scripts/bin so lipo and codesign wrap the system tools.
  // Override either and the next universal release dies at bundling/signing.
  expect(workflow).not.toMatch(/^\s*tauriScript:/m);
  const pkg = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8"));
  expect(pkg.scripts.tauri).toBe("node scripts/tauri.mjs");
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
  const uses = [...workflow.matchAll(/^\s*uses:\s+(\S+)/gm)].map((match) => match[1]);
  const floating = uses.filter((use) => !/@[0-9a-f]{40}$/.test(use));
  expect(floating).toEqual([]);
  for (const pin of [
    // The stable branch's head. That branch's action.yml defaults `toolchain`
    // to stable, so the pin freezes the action's code and keeps its behaviour.
    "dtolnay/rust-toolchain@b725eda525362e7cf34af9a7243cac1e3f01a7ec # stable",
    "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7",
    "actions/setup-node@949feb2413d6458794dcd2491c4babbbce0c15c1 # v7",
    "oven-sh/setup-bun@0c5077e51419868618aeaa5fe8019c62421857d6 # v2",
    "Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2",
    "tauri-apps/tauri-action@1deb371b0cd8bd54025b384f1cd735e725c4060f # v1",
    "azure/login@a641126d1b8aa4d1fa005f4f92df94a3a4c4c906 # v3.1.0",
    "taiki-e/install-action@073e1fd0bc889c9aee68dbaaa927cde1b5653a83 # v2",
    "anchore/sbom-action@dfcb83b97731532d72be422cbc51ee64adb6fd56 # v0.24.4",
    "actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2",
    "sigstore/cosign-installer@881c63bd87e38389154debd8331404ce7ca8a3ab # v4.1.4",
  ]) {
    expect(workflow).toContain(`uses: ${pin}`);
  }
});

it("does not persist credentials from any checkout", () => {
  const steps = workflow.split(/\n(?= {6}- )/);
  const checkouts = steps.filter((step) => step.includes("uses: actions/checkout@"));
  // Every job checks out the repository except the SLSA `provenance` job, which
  // only downloads the verified checksums manifest.
  expect(checkouts).toHaveLength(jobNames.filter((name) => name !== "provenance").length);
  for (const step of checkouts) {
    expect(step).toContain("persist-credentials: false");
  }
});

it("does not run dependency scripts in compile jobs and splits contents:write into publish", () => {
  const release = workflow.slice(workflow.indexOf("\n  release:"), workflow.indexOf("\n  publish:"));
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
  const release = job("release");
  for (const platform of ["ubuntu-22.04", "ubuntu-22.04-arm"]) {
    expect(release).toContain(`- platform: '${platform}'`);
  }
  const winRelease = job("windows-release");
  for (const platform of ["windows-latest", "windows-11-arm"]) {
    expect(winRelease).toContain(`- platform: '${platform}'`);
  }
  // macOS is the macos-* jobs, and its installers still arrive under the leg's artifact name.
  expect(release).not.toContain("- platform: 'macos-latest'");
  expect(job("macos-bundle")).toContain("name: release-assets-macos-latest");
  expect(release).toContain("if: startsWith(matrix.platform, 'ubuntu-')");
});

it("opens the bundled installers in verify, with the tools the runner image already has", () => {
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  const finalize = verify.indexOf("node scripts/release-state.mjs finalize");
  expect(finalize).toBeGreaterThan(0);
  // finalize refuses to run without a download directory, so it must be set
  // in the same step; and ten minutes was sized before eleven downloads.
  const step = verify.slice(verify.lastIndexOf("      - name:", finalize), finalize);
  expect(step).toContain("RELEASE_DOWNLOAD_DIR: ${{ runner.temp }}/bundles");
  expect(verify).toContain("timeout-minutes: 44");
  expect(verify).not.toContain("timeout-minutes: 10");
  // 7-Zip, rpm2cpio/cpio, and unsquashfs open MSI/NSIS, RPM, and AppImage;
  // nothing is installed and a missing tool fails by name.
  expect(verify).not.toMatch(/apt-get|apt install|msitools/);
  // One `command -v` per tool: `command -v a b` exits 0 when only one is found.
  expect(verify.slice(0, finalize)).toMatch(/command -v 7z\n\s+command -v gh\n\s+command -v cosign\n\s+command -v rpm2cpio\n\s+command -v cpio\n\s+command -v unsquashfs\n/);
  expect(verify).not.toContain("are not opened.");
  // A beta ships no rpm (scripts/check-release-assets.mjs bundleArgs), and the
  // summary says so rather than claiming fourteen installers and two rpms.
  expect(verify).toContain('if [[ "$RELEASE_TAG" == *-beta.* ]]; then');
  expect(verify).toContain("All twelve installers (a beta ships no .rpm)");
  expect(verify).toContain("All fourteen installers");
  expect(verify).toContain("All fourteen uploaded installers were downloaded from the draft");
  expect(verify).toContain("All twelve uploaded installers were downloaded from the draft");
  expect(verify).toContain("both Linux CLI tarballs");
  expect(verify).toContain("codesign --verify --deep --strict");
  // The names it requires come from Cargo.toml, not from this workflow.
  expect(verify).not.toContain("waylode-hook");
  expect(stateScript).toContain('declaredBinaryNames(readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml")');
  expect(stateScript).toContain("downloadDir: process.env.RELEASE_DOWNLOAD_DIR");
});

it("verifies uploaded draft macOS DMG and app archive on macOS with read-only permissions and DMG detach cleanup", () => {
  const verifyMacos = job("verify-macos");
  expect(verifyMacos).toContain("runs-on: macos-latest");
  expect(writeGrants(verifyMacos)).toEqual([]);
  expect(verifyMacos).toContain("contents: read");
  const limit = Number(/^ {4}timeout-minutes:\s*(\d+)/m.exec(verifyMacos)?.[1]);
  expect(limit).toBeGreaterThanOrEqual(20);
  expect(limit).toBeLessThanOrEqual(60);
  expect(verifyMacos).toContain("command -v gh");
  expect(verifyMacos).toContain("command -v hdiutil");
  expect(verifyMacos).toContain("command -v codesign");
  expect(verifyMacos).toContain("command -v tar");
  expect(verifyMacos).toContain("fetchReleaseAsset");
  expect(verifyMacos).toContain("verifyChecksumsManifest");
  expect(verifyMacos).toContain('"attach", "-nobrowse", "-readonly"');
  expect(verifyMacos).toContain('"detach"');
  expect(verifyMacos).toContain("finally {");
  expect(verifyMacos).toContain("inspectAppBundle");
  expect(verifyMacos).toContain("verifySignature: true");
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
  const checksumsBundleName = supplements.checksumsBundle;
  const rawBytes = (name: string) => Buffer.from(
    name === checksumsBundleName ? '{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}' : `bytes:${name}`,
  );
  const rawDigest = (name: string) => `sha256:${createHash("sha256").update(rawBytes(name)).digest("hex")}`;
  const sumsBytes = Buffer.from(
    formatChecksumsManifest(
      expectedAssetNames("1.2.3")
        .filter((name) => name !== checksumsName && name !== checksumsBundleName)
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
      binaries: ["waylode", "waylode-hook", "waylode-mcp", "waylode-ptyd", "wayloded"],
      fetchAsset: ({asset, dest}) => writeFileSync(dest, stubBytes(asset.name)),
      verifySignature: () => {},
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
  // The job spends, besides the budget: 3 min of checkout, setup-node and the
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

it("generates SBOMs in a read-only no-token job, attaches checksums and SBOMs in attest, mints SLSA provenance in an isolated job, signs SHA256SUMS.txt with keyless Cosign, and verifies both in finalize", () => {
  const sbom = job("sbom");
  expect(needs("sbom")).toEqual(["preflight"]);
  expect(writeGrants(sbom)).toEqual([]);
  expect(holdsToken(sbom)).toBe(false);
  expect(sbom).toContain("contents: read");
  expect(sbom).toContain("ref: refs/tags/${{ env.RELEASE_TAG }}");
  expect(sbom).not.toContain("ref: ${{ needs.preflight.outputs.commit }}");
  expect(pinsCheckoutFirst(sbom)).toBe(true);
  expect(sbom).toContain("run: bun install --frozen-lockfile --ignore-scripts");
  expect(sbom).toContain("uses: taiki-e/install-action@ba5e746c23a7afe3397118297613968c6e2d46e6 # v2");
  expect(sbom).toContain(
    "uses: anchore/sbom-action@dfcb83b97731532d72be422cbc51ee64adb6fd56 # v0.24.4",
  );
  expect(sbom).toContain("upload-release-assets: false");
  expect(sbom).toContain("cargo cyclonedx --manifest-path src-tauri/Cargo.toml");
  expect(sbom).toContain("name: release-sboms");
  expect(sbom).toContain("retention-days: 7");

  const attest = job("attest");
  expect(attest).toContain("needs: [preflight, ci-provenance, tests-complete, prepare, release, windows-release, macos-bundle, cli-linux, publish, sbom]");
  expect(attest).toContain("ref: ${{ needs.preflight.outputs.commit }}");
  expect(attest).toContain("name: release-sboms");
  expect(attest).toContain("RELEASE_CHECKSUMS_OUT:");
  expect(attest).toContain("run: node scripts/release-state.mjs attest");
  expect(attest).toContain("name: release-checksums-manifest");
  expect(attest).toContain("retention-days: 1");

  const provenance = job("provenance");
  expect(provenance).toContain("needs: [preflight, ci-provenance, tests-complete, prepare, release, windows-release, macos-bundle, publish, attest]");
  expect(provenance).toContain("name: release-checksums-manifest");
  expect(provenance).toContain("uses: actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2");
  expect(provenance).toContain("subject-checksums: ${{ steps.manifest.outputs.path }}");
  expect(provenance).toContain("subject-path: ${{ steps.manifest.outputs.path }}");

  expect(attest).toContain("name: release-checksums");

  const sign = job("sign");
  expect(sign).toContain("needs: [preflight, ci-provenance, tests-complete, prepare, release, windows-release, publish, attest]");
  expect(sign).toContain("ref: ${{ needs.preflight.outputs.commit }}");
  expect(sign).toContain("uses: sigstore/cosign-installer@881c63bd87e38389154debd8331404ce7ca8a3ab # v4.1.4");
  expect(sign).toContain("name: release-checksums");
  expect(sign).toContain('cosign sign-blob --yes --bundle "$RUNNER_TEMP/checksums/$CHECKSUMS_NAME.sigstore.json" "$file"');
  expect(sign).toContain("run: node scripts/release-state.mjs sign");
  expect(attest).not.toContain("bun install");
  expect(attest).not.toContain("anchore/sbom-action");
  expect(attest).not.toContain("taiki-e/install-action");
  expect(attest).not.toContain("cargo cyclonedx");

  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  expect(verify).toContain("needs: [preflight, ci-provenance, tests-frontend, tests-rust, tests-rust-extras, tests-complete, prepare, release, windows-release, macos-frontend, macos-arch, macos-bundle, cli-linux, sbom, publish, attest, provenance, sign, verify-macos]");
  expect(verify).toContain('if [ "${{ needs.sbom.result }}" != "success" ]; then');
  expect(verify).toContain('if [ "${{ needs.attest.result }}" != "success" ]; then');
  expect(verify).toContain('if [ "${{ needs.provenance.result }}" != "success" ]; then');
  expect(verify).toContain("gh attestation verify");
  expect(verify).toContain('if [ "${{ needs.sign.result }}" != "success" ]; then');
  expect(verify).toContain("uses: sigstore/cosign-installer@881c63bd87e38389154debd8331404ce7ca8a3ab # v4.1.4");
  expect(verify).toContain("RELEASE_WORKFLOW_REF: ${{ github.workflow_ref }}");
  expect(verify).toContain('if [ "${{ needs.verify-macos.result }}" != "success" ]; then');
});

it("builds headless Linux CLI tarballs without GTK/WebKit and verifies ELF dependencies with readelf", () => {
  const cli = job("cli-linux");
  expect(cli).toContain("- platform: 'ubuntu-22.04'");
  expect(cli).toContain("- platform: 'ubuntu-22.04-arm'");
  expect(cli).toContain("arch: 'x86_64'");
  expect(cli).toContain("arch: 'aarch64'");
  expect(cli).not.toMatch(/libwebkit2gtk|libgtk-3-dev|apt-get/);
  expect(cli).toContain("cargo build --release --locked --manifest-path src-tauri/Cargo.toml --no-default-features --bin waylode-mcp --bin waylode-hook");
  expect(cli).toContain("readelf -d");
  expect(cli).toContain("webkit|gtk|gdk|javascriptcore");
  expect(cli).toContain("waylode-cli_${version}_linux_${CLI_ARCH}.tar.gz");
  expect(cli).toContain("name: release-assets-cli-linux-${{ matrix.arch }}");
  expect(writeGrants(cli)).toEqual([]);
});

it("gives the sharded Rust test jobs headroom and installs pinned devmap and manvi", () => {
  const frontend = job("tests-frontend");
  expect(frontend).toContain("run: bun run check:vendor-edits");
  expect(frontend).toContain("run: bun run test:tz");

  const rustShards = job("tests-rust");
  const shardTimeout = Number(/timeout-minutes:\s*(\d+)/.exec(rustShards)?.[1]);
  expect(shardTimeout).toBeGreaterThanOrEqual(60);
  expect(shardTimeout).toBeLessThanOrEqual(180);
  expect(rustShards).toContain("cache-on-failure: true");
  const installDevmap = rustShards.indexOf("- name: Install devmap");
  const strictSchema = rustShards.indexOf("run: bun run check:vendor-schema\n");
  const installManvi = rustShards.indexOf("- name: Install manvi");
  const rustTests = rustShards.indexOf("- name: Rust Unit & Integration Tests (nextest shard)");
  expect(installDevmap).toBeGreaterThan(-1);
  expect(strictSchema).toBeGreaterThan(installDevmap);
  expect(installManvi).toBeGreaterThan(-1);
  expect(rustTests).toBeGreaterThan(installDevmap);
  expect(rustTests).toBeGreaterThan(installManvi);

  const rustExtras = job("tests-rust-extras");
  const extrasTimeout = Number(/timeout-minutes:\s*(\d+)/.exec(rustExtras)?.[1]);
  expect(extrasTimeout).toBeGreaterThanOrEqual(60);
  expect(rustExtras).toContain("cache-on-failure: true");
});

it("gives every build matrix leg its own limit, and each macOS compile one that fits a cold single-codegen-unit build", () => {
  // A shared 90-minute limit cancelled the v0.2.0-beta.2 macOS leg before its first
  // architecture pass finished; run 47635513607 then took 189m05s for the two passes in one job.
  const release = job("release");
  expect(release).toMatch(/^ {4}timeout-minutes: \$\{\{ matrix\.limit \}\}$/m);
  const winRelease = job("windows-release");
  expect(winRelease).toMatch(/^ {4}timeout-minutes: \$\{\{ matrix\.limit \}\}$/m);
  const entries = [
    ...release.split(/^ {10}- platform: /m).slice(1),
    ...winRelease.split(/^ {10}- platform: /m).slice(1),
  ];
  expect(entries.length).toBeGreaterThanOrEqual(4);
  const limits = new Map<string, number>();
  for (const entry of entries) {
    const platform = /^'([^']+)'/.exec(entry)?.[1] ?? "";
    const limit = Number(/^ {12}limit: (\d+)$/m.exec(entry)?.[1]);
    expect(platform, "matrix entry without a platform").not.toBe("");
    expect(Number.isInteger(limit) && limit > 0, `matrix leg ${platform} has no limit`).toBe(true);
    limits.set(platform, limit);
  }
  // The slowest of these four legs took 57m30s cold in run 47635513607 (57 minutes in 47562712800).
  const slowestOtherLegMinutes = 57.5;
  for (const [platform, limit] of limits) {
    expect(limit, `${platform} limit leaves under 25% over the slowest leg measured`).toBeGreaterThanOrEqual(Math.ceil(slowestOtherLegMinutes * 1.25));
    expect(limit, `${platform} limit exceeds the 360-minute hosted-job ceiling`).toBeLessThanOrEqual(360);
  }
  // One architecture per job. Two probe runs (2026-12-06, macos-latest, Apple M1 (Virtual),
  // cold): the compile jobs took 116.6 and 98.2 minutes in 47675613703, and 88.9 and 94.8
  // in 47702893706. Timeout is raised to 210 minutes for generous cold-build headroom.
  const archLimit = Number(/^ {4}timeout-minutes: (\d+)$/m.exec(job("macos-arch"))?.[1]);
  expect(archLimit).toBe(210);
  expect(archLimit).toBeLessThanOrEqual(360);
  for (const name of ["macos-frontend", "macos-bundle"]) {
    const limit = Number(/^ {4}timeout-minutes: (\d+)$/m.exec(job(name))?.[1]);
    expect(limit, name).toBeGreaterThanOrEqual(15);
    expect(limit, name).toBeLessThanOrEqual(60);
  }
});

it("builds macOS as one frontend, two compiles that embed it, and a bundle that compiles nothing", () => {
  // A `--target universal-apple-darwin` build compiles the architectures one after the
  // other in one job. Side by side they cost the slower one, but every `vite build` gets
  // a fresh random build id (scripts/app-version.mjs), so two frontend builds would put a
  // different frontend in each half of the app. The frontend is built once and shared.
  expect(workflow).not.toContain("args: '--target universal-apple-darwin'");
  const conf = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  // What the compile jobs turn off. If the hook is renamed or moved, this is the reminder.
  expect(conf.build.beforeBuildCommand).toBe("bun run build");

  const frontend = job("macos-frontend");
  expect(frontend).toContain("runs-on: ubuntu-latest");
  expect(frontend.match(/^ {8}run: bun run build$/gm)).toHaveLength(1);
  expect(frontend).toContain("dist_sha256: ${{ steps.stage.outputs.sha256 }}");
  expect(frontend).toContain("name: macos-frontend-dist");

  const arch = job("macos-arch");
  expect(arch).toContain("triple: [aarch64-apple-darwin, x86_64-apple-darwin]");
  expect(arch).toContain("targets: ${{ matrix.triple }}");
  // The Rust cache of one architecture is no use to the other.
  expect(arch).toContain("key: ${{ matrix.triple }}");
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

  const bundle = job("macos-bundle");
  expect(bundle).toContain("pattern: macos-bins-*");
  // Stitched by the repository wrapper, which builds every other [[bin]] from the main one.
  expect(bundle).toContain('scripts/bin/lipo -create -output "$out/$main"');
  expect(bundle).toContain('*) echo "::error::$file is not universal ($archs)."; exit 1 ;;');
  expect(bundle).toContain("bun tauri bundle --target universal-apple-darwin");
  expect(bundle).not.toContain("tauri build");
  expect(bundle).toContain("node scripts/check-release-assets.mjs --app src-tauri/target/universal-apple-darwin/release/bundle/macos/Waylode.app --universal --verify-signature");
  expect(bundle).toContain("node scripts/check-ptyd-release.mjs --binary src-tauri/target/universal-apple-darwin/release/waylode-ptyd");
  // The names are read from the upload steps, and each download asks for what
  // the job before it uploaded. Only the bundle job's artifact matches what
  // publish downloads: an intermediate one under release-assets-* would be
  // uploaded to the draft as if it were an installer.
  const uploaded = (name: string) => [...job(name).matchAll(/uses: actions\/upload-artifact@[^\n]*\n {8}with:\n {10}name: ([^\n]+)\n/g)].map(match => match[1]);
  expect(uploaded("macos-frontend")).toEqual(["macos-frontend-dist"]);
  expect(uploaded("macos-arch")).toEqual(["macos-bins-${{ matrix.triple }}"]);
  expect(uploaded("macos-bundle")).toEqual(["release-assets-macos-latest"]);
  expect(uploaded("sbom")).toEqual(["release-sboms"]);
  expect(arch).toContain(`          name: ${uploaded("macos-frontend")[0]}\n          path: \${{ runner.temp }}/frontend\n`);
  expect(uploaded("macos-arch")[0].startsWith("macos-bins-")).toBe(true);
  expect(job("publish")).toContain("pattern: release-assets-*");
  for (const name of [...uploaded("macos-frontend"), ...uploaded("macos-arch"), ...uploaded("sbom")]) expect(name.startsWith("release-assets-")).toBe(false);
});

it("shards tag-time Rust tests across 3 Linux nextest jobs verified by check-shard-coverage.mjs", () => {
  const rustShards = job("tests-rust");
  const limit = Number(/^ {4}timeout-minutes:\s*(\d+)/m.exec(rustShards)?.[1]);
  expect(limit).toBeGreaterThanOrEqual(60);
  expect(limit).toBeLessThanOrEqual(360);
  expect(rustShards).toContain("shard: [1, 2, 3]");
  expect(rustShards).toContain("--partition hash:${{ matrix.shard }}/3");
  expect(rustShards).toContain("--profile ci");
  expect(rustShards).toContain("--no-fail-fast");
  const complete = job("tests-complete");
  expect(complete).toContain("scripts/check-shard-coverage.mjs");
  expect(complete).toContain("--shards 3");
  expect(complete).not.toMatch(/^ {4}if:/m);
});

it("never lets a manual dispatch write the Rust cache from a tagged commit it built", () => {
  // A workflow_dispatch run belongs to the default branch's cache scope, so a cache saved
  // while building an arbitrary tag would be restored by CI on main (CodeQL
  // actions/cache-poisoning/poisonable-step). Only a tag push, scoped to its own ref, saves.
  const steps = workflow.split("uses: Swatinem/rust-cache@").slice(1);
  expect(steps.length).toBeGreaterThanOrEqual(2);
  for (const step of steps) {
    const block = step.split("\n      - name:")[0];
    expect(block).toContain("save-if: ${{ github.event_name == 'push' }}");
  }
});

it("saves to the Actions cache from a tag push only, whichever step does the saving", () => {
  // Same reason as the Rust cache above, for every other writer: explicit
  // actions/cache/save steps, and setup-bun's post step, which saves the Bun
  // executable unless `no-cache` is set.
  const steps = jobsSection.split(/\n(?= {6}- )/).slice(1);
  const using = (action: string) => steps.filter(step => step.includes(`uses: ${action}@`));
  const saves = using("actions/cache/save");
  expect(saves.length).toBeGreaterThanOrEqual(16);
  for (const step of saves) {
    const name = /- name: (.*)/.exec(step)?.[1] ?? step.slice(0, 80);
    expect(step, name).toMatch(/^ {8}if: \$\{\{ github\.event_name == 'push'( && [^\n|]+)? \}\}$/m);
  }
  // actions/cache (restore and save in one) would save in its post step.
  expect(using("actions/cache")).toEqual([]);
  const bun = using("oven-sh/setup-bun");
  expect(bun.length).toBeGreaterThanOrEqual(2);
  for (const step of bun) expect(step).toMatch(/^ {10}no-cache: \$\{\{ github\.event_name != 'push' \}\}$/m);
  // setup-go saves its module and build caches unless `cache: false`.
  for (const step of using("actions/setup-go")) expect(step).toMatch(/^ {10}cache: false$/m);
  // setup-node saves only with a `cache:` input or when package.json names npm.
  for (const step of using("actions/setup-node")) expect(step).not.toMatch(/^ {10}cache:/m);
  const manifest = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8"));
  expect(manifest.packageManager).not.toMatch(/^\^?npm(@|$)/);
  expect(manifest.devEngines?.packageManager).toBeUndefined();
});

it("verifies per-leg installer names, macOS app bundle integrity, release waylode-ptyd symbols, and preserves Rust cache on failure", () => {
  const prepare = workflow.slice(workflow.indexOf("\n  prepare:"), workflow.indexOf("\n  release:"));
  const prepareTimeout = Number(/timeout-minutes:\s*(\d+)/.exec(prepare)?.[1]);
  expect(prepareTimeout).toBeGreaterThanOrEqual(10);
  const release = job("release");
  expect(release).toContain("cache-on-failure: true");
  expect(job("macos-arch")).toContain("cache-on-failure: true");
  expect(release).toContain("node scripts/check-release-assets.mjs --bundles");
  expect(job("macos-bundle")).toContain("node scripts/check-release-assets.mjs --app src-tauri/target/universal-apple-darwin/release/bundle/macos/Waylode.app --universal");
  expect(release).toContain("node scripts/check-ptyd-release.mjs --binary src-tauri/target/release/waylode-ptyd");
  const verify = workflow.slice(workflow.indexOf("\n  verify:"));
  expect(verify).toContain("needs.preflight.result");
  expect(verify).toContain("needs.prepare.result");
  expect(stateScript).toContain("verifyChecksumsMetadata(release)");
  expect(stateScript).toContain("verifyChecksumsManifest(");
});

it("stages schema-verified DevCouncil and Manvi sidecars via platform Tauri overlays", () => {
  const unixOverlay = JSON.parse(readFileSync(new URL("../src-tauri/tauri.sidecars.conf.json", import.meta.url), "utf8"));
  const winOverlay = JSON.parse(readFileSync(new URL("../src-tauri/tauri.sidecars.windows.conf.json", import.meta.url), "utf8"));
  expect(unixOverlay.bundle.externalBin).toEqual([
    "binaries/devmap",
    "binaries/dcstore",
    "binaries/dcverify",
    "binaries/dcgrep",
    "binaries/manvi",
  ]);
  expect(winOverlay.bundle.externalBin).toEqual([
    "binaries/devmap",
    "binaries/dcstore",
    "binaries/dcverify",
    "binaries/dcgrep",
  ]);

  const release = job("release");
  expect(release).toContain('config="src-tauri/tauri.sidecars.conf.json"');
  expect(release).toContain('config="src-tauri/tauri.sidecars.windows.conf.json"');
  expect(release).toContain("--config ${{ steps.sidecar_config.outputs.config }}");
  expect(release).toContain("bun run check:vendor-schema -- --bin");

  const bundle = job("macos-bundle");
  expect(bundle).toContain("--config src-tauri/tauri.sidecars.conf.json");
  expect(bundle).toContain("bun run check:vendor-schema -- --bin");
});

it("signs, notarizes, staples, verifies, and cleans up macOS Developer ID credentials in macos-bundle", () => {
  const bundle = job("macos-bundle");
  expect(writeGrants(bundle)).toEqual([]);
  const importIdx = bundle.indexOf("- name: Import Apple Developer ID Signing Credentials");
  const bundleIdx = bundle.indexOf("- name: Bundle Without Compiling");
  const notarizeIdx = bundle.indexOf("- name: Notarize And Staple macOS Artifacts");
  const verifyIdx = bundle.indexOf("- name: Verify macOS Signatures, Gatekeeper, And Stapled Tickets");
  const stageIdx = bundle.indexOf("- name: Stage Release Installers");
  const uploadIdx = bundle.indexOf("- name: Upload Built Installers Artifact");
  const cleanupIdx = bundle.indexOf("- name: Clean Up Signing Keychain And Temporary Credentials");
  const order = [importIdx, bundleIdx, notarizeIdx, verifyIdx, stageIdx, uploadIdx, cleanupIdx];
  expect(order.every((i) => i > 0)).toBe(true);
  expect([...order].sort((a, b) => a - b)).toEqual(order);

  expect(bundle).toContain("security create-keychain");
  expect(bundle).toContain("APPLE_SIGNING_IDENTITY");
  expect(bundle).toContain("xcrun notarytool submit");
  expect(bundle).toContain("--wait");
  expect(bundle).toContain("xcrun stapler staple");
  expect(bundle).toContain("codesign --verify --deep --strict --verbose=2");
  expect(bundle).toContain("spctl --assess --type execute --verbose");
  expect(bundle).toContain("xcrun stapler validate");
  expect(bundle).toContain("security delete-keychain");
  expect(bundle.slice(cleanupIdx)).toContain("if: always()");
});

it("authenticates Windows signing legs via Azure OIDC without .pfx secrets and verifies Authenticode signatures before upload", () => {
  const win = job("windows-release");
  expect(writeGrants(win)).toEqual(["id-token: write"]);
  expect(win).not.toMatch(/\.pfx|PFX|WINDOWS_CERTIFICATE/i);
  const loginIdx = win.indexOf("- name: Azure OIDC Login");
  const configIdx = win.indexOf("- name: Configure Azure Trusted Signing");
  const buildIdx = win.indexOf("- name: Build Tauri Desktop Application");
  const verifyIdx = win.indexOf("- name: Verify Windows Authenticode Signatures");
  const uploadIdx = win.indexOf("- name: Upload Built Installers Artifact");
  const cleanupIdx = win.indexOf("- name: Clean Up Temporary Signing Metadata");
  const order = [loginIdx, configIdx, buildIdx, verifyIdx, uploadIdx, cleanupIdx];
  expect(order.every((i) => i > 0)).toBe(true);
  expect([...order].sort((a, b) => a - b)).toEqual(order);

  expect(win).toContain("Microsoft.Trusted.Signing.Client");
  expect(win).toContain("WAYLODE_REQUIRE_WINDOWS_SIGNING=1");
  expect(win).toContain("verify /pa /v");
  expect(win).toContain("Get-AuthenticodeSignature");
  expect(win).toContain("TimeStamperCertificate");
  expect(win.slice(cleanupIdx)).toContain("if: always()");
});
