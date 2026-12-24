// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { releaseArtifactNames } from "./check-release-assets.mjs";
import { ACTIONS, ALLOWED_RELEASE_REPOS, RELEASE_REPO } from "./publish-channel-manifests.mjs";
import { checkoutsPersistingCredentials, unpinnedActions, workflowsMissingPermissions } from "./check-workflows.mjs";

/**
 * The shape of the update-channel pipeline: who may read the signing key, who
 * may write, what triggers what. A workflow cannot be run from here, so these
 * pin the properties a review of the YAML would otherwise have to re-derive.
 */
const dir = new URL("../.github/workflows/", import.meta.url);
const read = (name: string) => readFileSync(new URL(name, dir), "utf8");
const release = read("release.yml");
const sign = read("sign-installers.yml");
const manifests = read("channel-manifests.yml");
const nightly = read("nightly.yml");
/** The YAML without comment lines, so a comment that names a forbidden thing is not mistaken for using it. */
const code = (yaml: string) => yaml.replace(/^\s*#.*$/gm, "");
const all = readdirSync(dir).filter((name) => name.endsWith(".yml"));

/** The text of one top-level job. */
function job(yaml: string, id: string): string {
  const start = yaml.indexOf(`\n  ${id}:\n`);
  expect(start, `job ${id}`).toBeGreaterThan(-1);
  const rest = yaml.slice(start + 1);
  const next = rest.slice(1).search(/\n {2}[a-z][a-z-]*:\n/);
  return next === -1 ? rest : rest.slice(0, next + 1);
}

describe("the signing key", () => {
  it("is read as secrets.TAURI_SIGNING_* only inside the two signing jobs, which run in the release-signing environment: no repository secret, no workflow_call passthrough", () => {
    // The key is an ENVIRONMENT secret: a repository secret is readable by a workflow on any branch.
    // Two jobs may read it: sign-installers.yml's `sign` (the updater payloads)
    // and release.yml's `sign-manifests` (the signed updater manifest and the
    // GPG-signed checksums). Each is held to the same rules below.
    const keyJobs = [
      ["sign-installers.yml", sign, "sign"],
      ["release.yml", release, "sign-manifests"],
    ] as const;
    for (const name of all) {
      const text = code(read(name));
      if (!keyJobs.some(([file]) => file === name)) expect(text, name).not.toMatch(/TAURI_SIGNING/);
    }
    for (const [name, yaml, id] of keyJobs) {
      const text = code(yaml);
      const outside = text.replace(code(job(yaml, id)), "");
      expect(outside, `${name} outside its ${id} job`).not.toMatch(/TAURI_SIGNING/);
      expect(job(yaml, id), `${name} ${id}`).toContain("environment: release-signing");
      expect([...text.matchAll(/secrets\.TAURI_SIGNING_\w+/g)].map((m) => m[0]).sort(), name).toEqual(["secrets.TAURI_SIGNING_PRIVATE_KEY", "secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD"]);
    }
    // No `secrets:` mapping anywhere on the path: the callers pass nothing, and the callee declares nothing.
    for (const name of ["release.yml", "nightly.yml", "sign-installers.yml", "build-installers.yml", "channel-manifests.yml"]) {
      expect(code(read(name)), name).not.toMatch(/^\s*secrets:/m);
    }
    for (const caller of [release, nightly]) {
      const mention = job(caller, "sign");
      expect(mention).toContain("uses: ./.github/workflows/sign-installers.yml");
      expect(mention).toContain("contents: read");
      expect(mention).toMatch(/tag: \$\{\{ [^}]*(tag|ref_name)[^}]* \}\}/);
    }
    // No other file of .github (a composite action, say) names the key either.
    const actions = new URL("../.github/actions/", import.meta.url);
    for (const entry of readdirSync(actions)) expect(readFileSync(new URL(`${entry}/action.yml`, actions), "utf8"), entry).not.toMatch(/TAURI_SIGNING/);
    for (const name of all) expect(code(read(name)), name).not.toMatch(/secrets:\s*inherit/);
  });

  it("reaches the CLI through the environment, in a read-only job that installs no dependency script", () => {
    const step = sign.slice(sign.indexOf("- name: Sign The Updater Payloads"));
    expect(step).toContain("TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}");
    expect(step).not.toMatch(/--private-key|\s-k\s|-f\s|--password|\s-p\s/);
    expect(sign).toContain("permissions:\n  contents: read");
    expect(job(sign, "sign")).toContain("contents: read");
    expect(sign).toContain("bun install --frozen-lockfile --ignore-scripts");
    expect(sign).not.toContain("contents: write");
    expect(sign).toContain("node scripts/sign-updater-assets.mjs");
    expect(sign).toContain("persist-credentials: false");
  });

  it("restores no cache in the key job, and reads the password as an optional secret with no declared inputs", () => {
    expect(job(sign, "sign")).toMatch(/uses: oven-sh\/setup-bun@[0-9a-f]{40} # v2\n\s+with:\n(?:\s+[\w-]+: [^\n]+\n)*\s+no-cache: true/);
    expect(code(job(sign, "sign"))).not.toMatch(/(?<!no-)cache:|actions\/cache|rust-cache/);
    expect(code(sign)).not.toMatch(/\n\s{4}secrets:/);
  });

  it("keeps the GPG release key to the same two signing jobs", () => {
    const keyJobs = [
      ["sign-installers.yml", sign, "sign"],
      ["release.yml", release, "sign-manifests"],
    ] as const;
    for (const name of all) {
      if (!keyJobs.some(([file]) => file === name)) expect(code(read(name)), name).not.toMatch(/GPG_PRIVATE_KEY|GPG_PASSPHRASE/);
    }
    for (const [name, yaml, id] of keyJobs) {
      const text = code(yaml);
      expect(text.replace(code(job(yaml, id)), ""), `${name} outside its ${id} job`).not.toMatch(/secrets\.GPG_/);
      expect([...text.matchAll(/secrets\.GPG_\w+/g)].map((m) => m[0]).sort(), name).toEqual(["secrets.GPG_PASSPHRASE", "secrets.GPG_PRIVATE_KEY"]);
    }
  });

  it("is read in release.yml's sign-manifests job under the same rules as the sign job", () => {
    // Read-only token, no cache restored into the job that holds the key, no
    // dependency install scripts, no persisted checkout credentials, and the
    // key handed to the signer through the environment, never on argv.
    const keyJob = job(release, "sign-manifests");
    const keyCode = code(keyJob);
    expect(keyJob).toContain("permissions:\n      contents: read");
    expect(keyCode).not.toMatch(/contents: write|id-token: write|attestations: write|packages: write/);
    expect(keyJob).toMatch(/uses: oven-sh\/setup-bun@[0-9a-f]{40} # v2\n\s+with:\n(?:\s+[\w-]+: [^\n]+\n)*\s+no-cache: true/);
    expect(keyCode).not.toMatch(/(?<!no-)cache:|actions\/cache|rust-cache/);
    expect(keyJob).toContain("bun install --frozen-lockfile --ignore-scripts");
    expect(keyJob).toContain("persist-credentials: false");
    const step = keyJob.slice(keyJob.indexOf("- name: Build And Sign Updater Manifest"));
    expect(step).toContain("TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}");
    const run = step.slice(step.indexOf("run: |"), step.indexOf("\n      - name:", 1));
    expect(run).not.toMatch(/\$\{\{\s*secrets\./);
    // The signer's own command line (up to the step's end) names no key or password.
    const signer = run.slice(run.indexOf("node scripts/sign-manifest.mjs"));
    expect(signer.length).toBeGreaterThan(0);
    expect(run).toContain("node scripts/sign-manifest.mjs");
    expect(signer).not.toMatch(/--private-key|\s-k\s|\s-f\s|--password|\s-p\s/);
  });


  it("is never in a job that holds a write token", () => {
    for (const [yaml, ids] of [[release, ["publish", "attest", "verify", "prepare"]], [nightly, ["tag", "publish", "manifests", "cleanup", "prune"]]] as const) {
      for (const id of ids) {
        // Comment lines stripped: the comment above the next job, which a
        // job's text runs up to, names the key it describes without using it.
        const text = code(job(yaml, id));
        expect(text, id).not.toContain("TAURI_SIGNING");
        expect(text, id).not.toContain("secrets.TAURI");
      }
    }
  });
});

describe("release.yml", () => {
  it("builds through the shared matrix, signs, and uploads installers plus signatures from a job with no key", () => {
    expect(job(release, "release")).toContain("uses: ./.github/workflows/build-installers.yml");
    expect(job(release, "release")).toContain("commit: ${{ needs.preflight.outputs.commit }}");
    const publish = job(release, "publish");
    expect(publish).toContain("needs: [preflight, tests, prepare, release, sign, headless-cli, headless-suite]");
    expect(publish).toContain("name: release-signatures");
    expect(publish).toContain("expectedUploadNames");
    expect(publish).not.toContain("bun install");
    expect(release).toContain("- 'v*'");
    // release.yml fires on v* tags and one explicit tag: it has no nightly path.
    expect(code(release)).not.toMatch(/nightly/i);
  });

  it("reports a failed signing step as an incomplete draft", () => {
    const verify = job(release, "verify");
    expect(verify).toContain("needs.sign.result");
    expect(verify).toContain("Signing the updater payloads concluded");
  });
});

describe("channel-manifests.yml", () => {
  it("runs on a published release, is callable, and can be re-dispatched for one tag", () => {
    expect(manifests).toMatch(/release:\n\s+types: \[published\]/);
    expect(manifests).toContain("workflow_call:");
    expect(manifests).toContain("workflow_dispatch:");
  });

  it("offers exactly the publisher's actions as dispatch inputs, validated by the script and passed through env, never interpolated", () => {
    const options = /action:[\s\S]*?options: \[([^\]]+)\]/.exec(manifests)?.[1].split(",").map((s) => s.trim());
    expect(options).toEqual([...ACTIONS]);
    for (const input of ["tag", "version", "channel", "reason", "rollout_percent"]) expect(manifests).toMatch(new RegExp(`\\n      ${input}:\\n`));
    const step = manifests.slice(manifests.indexOf("- name: Publish The Manifests"));
    expect(step).not.toMatch(/\$\{\{\s*inputs\./);
    for (const flag of ["--action", "--tag", "--version", "--channel", "--reason", "--rollout-percent"]) expect(step).toContain(flag);
    // The checkout keeps tags and history: annotations and the changelog at each tag are read from the clone.
    expect(manifests).toMatch(/fetch-depth: 0\n\s+fetch-tags: true/);
    expect(manifests).not.toMatch(/TAURI_SIGNING|secrets\.[A-Z_]*KEY/);
  });

  it("serialises every manifest write in one literal concurrency group that never cancels", () => {
    const group = /concurrency:\n\s+group: (.+)\n\s+cancel-in-progress: (.+)/.exec(manifests);
    expect(group?.[1]).toBe("update-channels-manifests");
    expect(group?.[1]).not.toContain("github.workflow");
    expect(group?.[2]).toBe("false");
    // The nightly reaches it by calling it, so it shares this group instead of making its own.
    expect(job(nightly, "manifests")).toContain("uses: ./.github/workflows/channel-manifests.yml");
    expect(nightly).not.toContain("update-channels-manifests");
  });

  it("skips only a release event for a tag that is not a v* release, and holds no signing key", () => {
    expect(manifests).toContain("github.event_name != 'release' || startsWith(github.event.release.tag_name, 'v')");
    expect(manifests).not.toContain("TAURI_SIGNING");
    expect(manifests).toContain("node scripts/publish-channel-manifests.mjs");
    expect(job(manifests, "publish")).toContain("contents: write");
  });

  it("supports stable, labs, beta, and nightly channels and labs-* release tags", () => {
    expect(manifests).toMatch(/stable,\s*labs,\s*beta/);
    expect(manifests).toContain("startsWith(github.event.release.tag_name, 'labs-')");
    expect(manifests).toContain("bharathvbcr/waylode-releases");
    expect(manifests).toContain("secrets.WAYLODE_RELEASES_TOKEN");
    expect(manifests).toContain(
      "GH_TOKEN: ${{ env.GH_REPO == github.repository && secrets.GITHUB_TOKEN || secrets.WAYLODE_RELEASES_TOKEN }}",
    );
  });

  it("keeps the default release repository aligned across release.yml, channel-manifests.yml, publish-channel-manifests.mjs, tauri.conf.json, and updater.rs", () => {
    const canonicalRepo = "bharathvbcr/GitPulse";
    const canonicalUrl = `https://github.com/${canonicalRepo}`;

    // release.yml publishes all assets to github.repository (bharathvbcr/GitPulse).
    for (const id of ["prepare", "publish", "attest", "sign-manifests", "verify"]) {
      expect(job(release, id), `release.yml job ${id}`).toContain("GH_REPO: ${{ github.repository }}");
    }

    // channel-manifests.yml defaults both workflow_dispatch input and job GH_REPO to bharathvbcr/GitPulse.
    expect(manifests).toMatch(/\n\s+repo:\n[\s\S]*?\n\s+default:\s*bharathvbcr\/GitPulse\n/);
    expect(manifests).toContain(`GH_REPO: \${{ inputs.repo || '${canonicalRepo}' }}`);

    // scripts/publish-channel-manifests.mjs defaults RELEASE_REPO to bharathvbcr/GitPulse while allowlisting waylode-releases.
    expect(RELEASE_REPO).toBe(canonicalRepo);
    expect(ALLOWED_RELEASE_REPOS).toContain(canonicalRepo);
    expect(ALLOWED_RELEASE_REPOS).toContain("bharathvbcr/waylode-releases");

    // src-tauri/tauri.conf.json points all updater endpoints at bharathvbcr/GitPulse.
    const tauriConf = JSON.parse(
      readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"),
    ) as { plugins?: { updater?: { endpoints?: string[] } } };
    const endpoints = tauriConf.plugins?.updater?.endpoints ?? [];
    expect(endpoints.length).toBeGreaterThanOrEqual(4);
    for (const endpoint of endpoints) {
      expect(endpoint.startsWith(`${canonicalUrl}/releases/download/update-channels/`), endpoint).toBe(true);
    }

    // src-tauri/src/desktop/updater.rs resolves REPOSITORY_URL to https://github.com/bharathvbcr/GitPulse.
    const updaterRs = readFileSync(new URL("../src-tauri/src/desktop/updater.rs", import.meta.url), "utf8");
    const cargoToml = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");
    const directRepoMatch = /pub const REPOSITORY_URL: &str = "([^"]+)";/.exec(updaterRs);
    const usesCargoPkgRepo = updaterRs.includes('pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");');
    expect(directRepoMatch !== null || usesCargoPkgRepo).toBe(true);
    if (directRepoMatch) {
      expect(directRepoMatch[1]).toBe(canonicalUrl);
    } else {
      expect(cargoToml).toMatch(new RegExp(`^repository\\s*=\\s*"${canonicalUrl.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"`, "m"));
    }
  });
});

describe("nightly.yml", () => {
  const crons = (name: string) => [...read(name).matchAll(/cron:\s*'([^']+)'|cron:\s*"([^"]+)"/g)].map((m) => m[1] ?? m[2]);

  it("runs daily off the hour at a time no other workflow uses, and can be dispatched", () => {
    const [mine] = crons("nightly.yml");
    expect(crons("nightly.yml")).toHaveLength(1);
    const [minute, hour, dom, month, dow] = mine.split(" ");
    expect(Number(minute)).not.toBe(0);
    expect(Number(minute)).not.toBe(30);
    expect([dom, month, dow]).toEqual(["*", "*", "*"]);
    for (const other of all.filter((name) => name !== "nightly.yml")) {
      for (const cron of crons(other)) {
        const [m, h] = cron.split(" ");
        expect(`${m} ${h}`, `${other} ${cron}`).not.toBe(`${minute} ${hour}`);
      }
    }
    expect(nightly).toContain("workflow_dispatch:");
  });

  it("never pushes a branch and never builds anything but the planned main commit", () => {
    const pushes = [...nightly.matchAll(/git push [^\n]*/g)].map((m) => m[0]);
    expect(pushes).toHaveLength(1);
    expect(pushes[0]).toContain('"refs/tags/$NIGHTLY_TAG"');
    expect(nightly).not.toMatch(/git push[^\n]*(main|HEAD|--force|-f\b)/);
    expect(job(nightly, "tag")).toContain("ref: ${{ needs.plan.outputs.head }}");
    expect(job(nightly, "plan")).toContain("ref: ${{ env.DEFAULT_BRANCH }}");
    expect(nightly).toContain("node scripts/bump-release-version.mjs --nightly");
    expect(nightly).toContain('node scripts/check-release-version.mjs --tag "$NIGHTLY_TAG"');
  });

  it("hands the pushed tag's token to git through an askpass helper, never argv or the config", () => {
    expect(job(nightly, "tag")).toContain("GIT_ASKPASS=");
    expect(nightly).not.toMatch(/x-access-token:\$|extraheader|persist-credentials: true/);
  });

  it("builds and signs through the shared workflows with the nightly's commit and version", () => {
    expect(job(nightly, "build")).toContain("uses: ./.github/workflows/build-installers.yml");
    expect(job(nightly, "build")).toContain("commit: ${{ needs.tag.outputs.commit }}");
    expect(job(nightly, "sign")).toContain("version: ${{ needs.plan.outputs.version }}");
    expect(job(nightly, "publish")).toContain("needs: [plan, tag, build, sign]");
    expect(job(nightly, "publish")).toContain("node scripts/nightly-release.mjs publish");
    expect(job(nightly, "manifests")).toContain("needs: [plan, publish]");
  });

  it("grants write only to the jobs that need it, and keeps the last seven", () => {
    const writers = ["plan", "tag", "build", "sign", "publish", "manifests", "cleanup", "prune"].filter((id) => job(nightly, id).includes("contents: write"));
    expect(writers).toEqual(["tag", "publish", "manifests", "cleanup", "prune"]);
    expect(nightly).toContain("permissions:\n  contents: read");
    expect(job(nightly, "prune")).toContain("node scripts/nightly-release.mjs prune --keep 7");
    expect(nightly).toMatch(/concurrency:\n\s+group: nightly\n\s+cancel-in-progress: false/);
  });

  it("removes a failed run's tag and draft, only that run's, and only after a failure or cancellation", () => {
    const cleanup = job(nightly, "cleanup");
    expect(cleanup).toContain("needs: [plan, tag, build, sign, publish, manifests]");
    expect(cleanup).toMatch(/if: \$\{\{ always\(\) && [^\n]*needs\.plan\.outputs\.skip == 'false'[^\n]*'failure'[^\n]*'cancelled'/);
    expect(cleanup).toContain("NIGHTLY_TAG: ${{ needs.plan.outputs.tag }}");
    expect(cleanup).toContain('node scripts/nightly-release.mjs cleanup --tag "$NIGHTLY_TAG"');
    expect(cleanup).not.toMatch(/prune|--keep|git push|TAURI/);
    expect(cleanup).toContain("persist-credentials: false");
  });

  it("runs only in the owner's repository, never a fork", () => {
    expect(job(nightly, "plan")).toContain("if: github.repository == 'bharathvbcr/GitPulse'");
    expect(job(nightly, "cleanup")).toContain("github.repository == 'bharathvbcr/GitPulse'");
  });

  it("skips every later job when the plan decides not to cut", () => {
    expect(job(nightly, "tag")).toContain("needs.plan.outputs.skip == 'false'");
    for (const id of ["build", "sign", "publish", "manifests", "prune"]) {
      expect(job(nightly, id), id).toMatch(/needs: \[[^\]]*(tag|publish|manifests)/);
    }
  });
});

describe("every new workflow meets the repository's workflow policy", () => {
  it("pins actions, never persists a checkout token, and declares workflow-level permissions", () => {
    for (const name of ["build-installers.yml", "sign-installers.yml", "channel-manifests.yml", "nightly.yml"]) {
      const yaml = read(name);
      expect(unpinnedActions(yaml).filter((use) => !use.startsWith("./")), name).toEqual([]);
      expect(checkoutsPersistingCredentials(yaml), name).toEqual([]);
    }
    expect(workflowsMissingPermissions(fileURLToPath(new URL(".", dir)))).toEqual([]);
  });
});

describe("the artifact handoff", () => {
  const actionYaml = readFileSync(new URL("../.github/actions/download-release-assets/action.yml", import.meta.url), "utf8");

  it("downloads exactly the build artifacts by name, in the order and set check-release-assets owns", () => {
    const named = [...actionYaml.matchAll(/^\s+name: (release-assets-[\w.-]+)$/gm)].map((m) => m[1]).sort();
    expect(named).toEqual(releaseArtifactNames());
    const steps = [...actionYaml.matchAll(/- name: Download (release-assets-[\w.-]+)\n\s+uses: [^\n]+\n\s+with:\n\s+name: (release-assets-[\w.-]+)\n/g)];
    expect(steps).toHaveLength(releaseArtifactNames().length);
    for (const [, title, name] of steps) expect(title).toBe(name);
    expect(code(actionYaml)).not.toMatch(/^\s+(pattern|merge-multiple):/m);
  });

  it("is used by every consumer, and no workflow downloads release-assets-* by glob", () => {
    for (const [name, text] of [["sign-installers.yml", sign], ["release.yml", release], ["nightly.yml", nightly]] as const) {
      expect(code(text), name).toContain("uses: ./.github/actions/download-release-assets");
      expect(code(text), name).not.toMatch(/pattern:\s*release-assets/);
      expect(code(text), name).not.toMatch(/merge-multiple/);
    }
    for (const name of all) expect(code(read(name)), name).not.toMatch(/release-assets-\*/);
  });

  it("uploads the update metadata with the signatures, from the one job that signs", () => {
    expect(job(sign, "sign")).toMatch(/path: \|\n\s+\$\{\{ runner\.temp \}\}\/release-assets\/\*\.sig\n\s+\$\{\{ runner\.temp \}\}\/release-assets\/Waylode_\*_update-meta\.json/);
  });
});
