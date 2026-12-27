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

/**
 * The only places that may name the updater key: one step of one job in each of
 * two workflows, and in that step only these exact lines. `sign` signs the
 * update payloads and their metadata; `sign-manifests` signs the release's
 * updater manifest (docs/RELEASE_SIGNING.md).
 */
const KEY_ENV = [
  "TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}",
  "TAURI_SIGNING_PRIVATE_KEY_PASSWORD: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}",
];
const KEY_JOBS = [
  { file: "sign-installers.yml", job: "sign", step: "Sign The Updater Payloads", other: [] as string[] },
  {
    file: "release.yml",
    job: "sign-manifests",
    step: "Build And Sign Updater Manifest",
    // The step refuses to run without a key; it prints the name, never the value.
    other: [
      'if [ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then',
      'echo "::error::TAURI_SIGNING_PRIVATE_KEY is missing in environment release-signing."',
    ],
  },
];

/** The only jobs that may pass secrets on, and the only workflow that may be given any. */
const SECRET_CALLERS = [
  { file: "release.yml", job: "sign" },
  { file: "nightly.yml", job: "sign" },
];
const SECRET_CALLEE = "sign-installers.yml";

/** The `secrets:` block at `indent` spaces in `text`: its own line and everything nested under it. */
function secretsBlock(text: string, indent: number): string[] {
  const lines = code(text).split("\n").filter((line) => line.trim() !== "");
  const start = lines.findIndex((line) => new RegExp(`^ {${indent}}secrets:`).test(line));
  if (start < 0) return [];
  const length = lines.slice(start + 1).findIndex((line) => line.search(/\S/) <= indent);
  return lines.slice(start, length < 0 ? undefined : start + 1 + length);
}

/**
 * Every way the secrets passed to the signing workflow differ from the ones it
 * reads. GitHub turns a name that is not passed into an empty string without an
 * error, so a missing one would only show in the middle of a release.
 */
function passedSecretProblems(files: Readonly<Record<string, string>>): string[] {
  const problems: string[] = [];
  const callee = files[SECRET_CALLEE];
  const names = [...new Set([...code(callee).matchAll(/\bsecrets\.(\w+)/g)].map((m) => m[1]))].sort();
  const compare = (where: string, actual: string[], expected: string[]) => {
    for (const line of expected) if (!actual.includes(line)) problems.push(`${where} lacks: ${line}`);
    for (const line of actual) if (!expected.includes(line)) problems.push(`${where} has: ${line}`);
    if (new Set(actual).size !== actual.length) problems.push(`${where} repeats a name`);
  };
  const declared = secretsBlock(callee.slice(0, callee.indexOf("\njobs:\n")), 4);
  compare(
    `${SECRET_CALLEE} declaration`,
    declared.slice(1).join("\n").split(/\n(?= {6}\S)/).map((entry) => entry.trim().replace(/\n\s*/g, " ")),
    names.map((name) => `${name}: required: true`),
  );
  for (const { file, job: id } of SECRET_CALLERS) {
    const block = secretsBlock(job(files[file], id), 4);
    if (block[0]?.trim() !== "secrets:") problems.push(`${file} ${id} does not pass its secrets by name: ${block[0]?.trim() ?? "none"}`);
    compare(`${file} ${id}`, block.slice(1).map((line) => line.trim()), names.map((name) => `${name}: \${{ secrets.${name} }}`));
  }
  return problems;
}

/**
 * Every way `files` (path to YAML) lets the updater key out of KEY_JOBS. It
 * reads lines, not YAML, and allows only what it recognises: a mention in any
 * other shape or place is a problem.
 */
function signingKeyProblems(files: Readonly<Record<string, string>>): string[] {
  const problems: string[] = [];
  const seen = new Map<string, string[]>();
  const jobLines = new Map<string, string[]>();
  for (const [file, yaml] of Object.entries(files)) {
    let inJobs = false;
    let jobId = "";
    let inSteps = false;
    let step = "";
    for (const line of code(yaml).split("\n")) {
      if (/^\S/.test(line)) {
        inJobs = /^jobs:\s*$/.test(line);
        jobId = "";
        inSteps = false;
        step = "";
      } else if (inJobs && /^ {2}\S/.test(line)) {
        jobId = line.trim().replace(/:$/, "");
        inSteps = false;
        step = "";
      } else if (jobId && /^ {4}\S/.test(line)) {
        inSteps = /^ {4}steps:\s*$/.test(line);
        step = "";
      } else if (inSteps && /^ {6}- /.test(line)) {
        step = /^ {6}- name: (.+)$/.exec(line)?.[1] ?? "(unnamed)";
      }
      if (jobId) jobLines.set(`${file}#${jobId}`, [...(jobLines.get(`${file}#${jobId}`) ?? []), line]);
      const where = `${file} ${jobId || "(outside jobs)"} / ${step || "(outside steps)"}: ${line.trim()}`;
      const inCaller = !inSteps && SECRET_CALLERS.some((c) => c.file === file && c.job === jobId);
      const inDeclaration = !inJobs && file === SECRET_CALLEE;
      const passes = (inCaller || inDeclaration) && line === "    secrets:";
      if (/^\s*["']?secrets["']?\s*:/.test(line) && !passes) problems.push(`secrets passed between workflows: ${where}`);
      if (/toJSON\(\s*secrets|\bsecrets\s*\[/i.test(line)) problems.push(`secrets read without naming one: ${where}`);
      if (!/TAURI_SIGNING/i.test(line)) continue;
      // The two names on their way to the signing workflow; passedSecretProblems holds the blocks to the exact names.
      if (inCaller && KEY_ENV.some((entry) => line === `      ${entry}`)) continue;
      if (inDeclaration && /^ {6}TAURI_SIGNING_PRIVATE_KEY(?:_PASSWORD)?:$/.test(line)) continue;
      const allowed = KEY_JOBS.find((k) => k.file === file && k.job === jobId && k.step === step);
      if (!allowed || ![...KEY_ENV, ...allowed.other].includes(line.trim())) problems.push(`key named elsewhere: ${where}`);
      else seen.set(`${file}#${jobId}`, [...(seen.get(`${file}#${jobId}`) ?? []), line.trim()]);
    }
  }
  for (const { file, job: id, other } of KEY_JOBS) {
    const at = `${file} ${id}`;
    if ([...(seen.get(`${file}#${id}`) ?? [])].sort().join("\n") !== [...KEY_ENV, ...other].sort().join("\n")) {
      problems.push(`${at} does not read the key exactly once`);
    }
    const lines = jobLines.get(`${file}#${id}`) ?? [];
    const environments = lines.filter((line) => /^ {4}["']?environment\b/.test(line)).map((line) => line.trim());
    if (environments.join() !== "environment: release-signing") problems.push(`${at} is outside the release-signing environment`);
    const start = lines.findIndex((line) => /^ {4}["']?permissions\b/.test(line));
    const block = start < 0 ? [] : [lines[start].trim()];
    for (let i = start + 1; start >= 0 && i < lines.length && !/^ {0,4}\S/.test(lines[i]); i += 1) {
      if (lines[i].trim()) block.push(lines[i].trim());
    }
    if (block.join("|") !== "permissions:|contents: read") problems.push(`${at} permissions are not exactly contents: read`);
  }
  return problems;
}

/** Every workflow and composite action of this repository, by path under .github. */
function githubYaml(): Record<string, string> {
  const actions = new URL("../.github/actions/", import.meta.url);
  return Object.fromEntries([
    ...all.map((name) => [name, read(name)]),
    ...readdirSync(actions).map((name) => [`actions/${name}`, readFileSync(new URL(`${name}/action.yml`, actions), "utf8")]),
  ]);
}

describe("the signing key", () => {
  it("is read by exactly two jobs, both read-only in the release-signing environment, and by one step of each", () => {
    expect(all.length).toBeGreaterThan(10);
    expect(signingKeyProblems(githubYaml())).toEqual([]);
  });

  // A mutated copy per leak. Each must be refused for the reason it names.
  const envLine = "          TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n";
  const jobOf = (file: string, id: string, edit: (text: string) => string) => (files: Record<string, string>) => {
    const before = job(files[file], id);
    return { ...files, [file]: files[file].replace(before, () => edit(before)) };
  };
  const mutations: [string, (files: Record<string, string>) => Record<string, string>, RegExp][] = [
    ["a third job reads it", jobOf("release.yml", "publish", (j) => j.replace("    steps:\n", () => `    env:\n      TAURI_SIGNING_PRIVATE_KEY: \${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n    steps:\n`)), /key named elsewhere: release\.yml publish/],
    ["a third job in the same environment reads it", jobOf("sign-installers.yml", "sign-macos", (j) => j.replace("        env:\n", () => `        env:\n${envLine}`)), /key named elsewhere: sign-installers\.yml sign-macos/],
    ["a new job is appended with a quoted name", (f) => ({ ...f, "sign-installers.yml": `${f["sign-installers.yml"]}\n  "extra":\n    environment: release-signing\n    steps:\n      - name: Sign The Updater Payloads\n        env:\n${envLine}` }), /key named elsewhere: sign-installers\.yml "extra"/],
    ["another workflow reads it", (f) => ({ ...f, "nightly.yml": `${f["nightly.yml"]}\n  extra:\n    steps:\n      - name: x\n        env:\n${envLine}` }), /key named elsewhere: nightly\.yml extra/],
    ["a composite action reads it", (f) => ({ ...f, "actions/x": "runs:\n  steps:\n    - run: echo $TAURI_SIGNING_PRIVATE_KEY\n" }), /key named elsewhere: actions\/x/],
    ...KEY_JOBS.flatMap(({ file, job: id, step }): typeof mutations => [
      [`${id}: the key moves to the job's env`, jobOf(file, id, (j) => j.replace("    steps:\n", () => `    env:\n      TAURI_SIGNING_PRIVATE_KEY: \${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n    steps:\n`)), /key named elsewhere: .* \(outside steps\)/],
      [`${id}: another step reads it`, jobOf(file, id, (j) => j.replace("      - name: Setup Bun\n", () => `      - name: Setup Bun\n        env:\n${envLine}`)), /key named elsewhere: .* \/ Setup Bun/],
      [`${id}: the signing step prints it`, jobOf(file, id, (j) => j.replace(`      - name: ${step}\n`, () => `      - name: ${step}\n        if: \${{ secrets.TAURI_SIGNING_PRIVATE_KEY != '' }}\n`)), /key named elsewhere/],
      [`${id}: the environment is dropped, leaving a repository secret`, jobOf(file, id, (j) => j.replace("    environment: release-signing\n", "")), /outside the release-signing environment/],
      [`${id}: the environment is another one`, jobOf(file, id, (j) => j.replace("environment: release-signing", "environment: staging")), /outside the release-signing environment/],
      [`${id}: contents becomes writable`, jobOf(file, id, (j) => j.replace("contents: read", "contents: write")), /permissions are not exactly/],
      [`${id}: a second permission is writable`, jobOf(file, id, (j) => j.replace("      contents: read\n", "      contents: read\n      id-token: write\n")), /permissions are not exactly/],
      [`${id}: permissions are write-all`, jobOf(file, id, (j) => j.replace("    permissions:\n      contents: read\n", "    permissions: write-all\n")), /permissions are not exactly/],
      [`${id}: permissions are left to the workflow`, jobOf(file, id, (j) => j.replace("    permissions:\n      contents: read\n", "")), /permissions are not exactly/],
    ]),
    ["a caller inherits every secret", jobOf("release.yml", "sign", (j) => j.replace("    secrets:\n", "    secrets: inherit\n")), /secrets passed between workflows: release\.yml sign/],
    ["a caller passes secrets to another workflow", jobOf("release.yml", "release", (j) => j.replace("    with:\n", () => "    secrets:\n      key: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n    with:\n")), /secrets passed between workflows: release\.yml release/],
    ["a caller passes the key under another name", jobOf("nightly.yml", "sign", (j) => j.replace("    secrets:\n", () => "    secrets:\n      key: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n")), /key named elsewhere: nightly\.yml sign/],
    ["another called workflow declares a secret", (f) => ({ ...f, "build-installers.yml": f["build-installers.yml"].replace("  workflow_call:\n", "  workflow_call:\n    secrets:\n      key:\n        required: true\n") }), /secrets passed between workflows: build-installers\.yml \(outside jobs\)/],
    ["every secret is dumped", jobOf("release.yml", "publish", (j) => j.replace("    steps:\n", "    env:\n      ALL: ${{ toJSON(secrets) }}\n    steps:\n")), /secrets read without naming one/],
  ];
  it.each(mutations)("refuses a copy where %s", (_name, mutate, reason) => {
    const files = githubYaml();
    const mutated = mutate(files);
    expect(Object.keys(mutated).some((name) => mutated[name] !== files[name]), "the mutation changed nothing").toBe(true);
    expect(signingKeyProblems(mutated).join("\n")).toMatch(reason);
  });

  it("is passed to the signing workflow by name, with every other secret it reads and no more", () => {
    expect(passedSecretProblems(githubYaml())).toEqual([]);
  });

  const dropLine = (name: string) => (j: string) => j.replace(`      ${name}: \${{ secrets.${name} }}\n`, "");
  const passMutations: typeof mutations = [
    ...SECRET_CALLERS.flatMap(({ file, job: id }): typeof mutations => [
      [`${file} passes nothing`, jobOf(file, id, (j) => j.replace(`${secretsBlock(j, 4).join("\n")}\n`, "")), /does not pass its secrets by name: none/],
      [`${file} inherits every secret`, jobOf(file, id, (j) => j.replace("    secrets:\n", "    secrets: inherit\n")), /does not pass its secrets by name: secrets: inherit/],
      [`${file} forgets one`, jobOf(file, id, dropLine("APPLE_API_ISSUER")), /sign lacks: APPLE_API_ISSUER/],
      [`${file} passes one the workflow does not read`, jobOf(file, id, (j) => j.replace("    secrets:\n", () => "    secrets:\n      EXTRA: ${{ secrets.EXTRA }}\n")), /sign has: EXTRA/],
      [`${file} passes one under another's name`, jobOf(file, id, (j) => j.replace("secrets.APPLE_ID }}", "secrets.APPLE_TEAM_ID }}")), /sign has: APPLE_ID: \$\{\{ secrets\.APPLE_TEAM_ID/],
    ]),
    ["a declared secret is optional, so that a caller may forget it", (f) => ({ ...f, [SECRET_CALLEE]: f[SECRET_CALLEE].replace("GPG_PASSPHRASE:\n        required: true", "GPG_PASSPHRASE:\n        required: false") }), /declaration has: GPG_PASSPHRASE: required: false/],
    ["a signing job reads a secret nobody passes", (f) => ({ ...f, [SECRET_CALLEE]: f[SECRET_CALLEE].replace("secrets.GPG_PASSPHRASE", "secrets.GPG_OTHER") }), /declaration lacks: GPG_OTHER/],
  ];
  it.each(passMutations)("refuses a copy where %s", (_name, mutate, reason) => {
    const files = githubYaml();
    const mutated = mutate(files);
    expect(Object.keys(mutated).some((name) => mutated[name] !== files[name]), "the mutation changed nothing").toBe(true);
    expect(passedSecretProblems(mutated).join("\n")).toMatch(reason);
  });

  it("reaches no other called workflow, and its callers hold no write token and name the tag", () => {
    for (const name of ["build-installers.yml", "channel-manifests.yml"]) {
      expect(code(read(name)), name).not.toMatch(/^\s*secrets:/m);
    }
    for (const caller of [release, nightly]) {
      const mention = job(caller, "sign");
      expect(mention).toContain("uses: ./.github/workflows/sign-installers.yml");
      expect(mention).toContain("contents: read");
      expect(mention).toMatch(/tag: \$\{\{ [^}]*(tag|ref_name)[^}]* \}\}/);
    }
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

  it("restores no cache in the key job, and reads the password as an optional secret", () => {
    expect(job(sign, "sign")).toMatch(/uses: oven-sh\/setup-bun@[0-9a-f]{40} # v2\n\s+with:\n(?:\s+[\w-]+: [^\n]+\n)*\s+no-cache: true/);
    expect(code(job(sign, "sign"))).not.toMatch(/(?<!no-)cache:|actions\/cache|rust-cache/);
  });

  it("keeps the GPG release key to the same two signing jobs", () => {
    const keyJobs = [
      ["sign-installers.yml", sign, "sign"],
      ["release.yml", release, "sign-manifests"],
    ] as const;
    // The jobs that pass the key on by name are held to exact lines above.
    const passing = Object.fromEntries(SECRET_CALLERS.map(({ file, job: id }) => [file, code(job(read(file), id))]));
    const withoutPassing = (name: string, text: string) => text.replace(passing[name] ?? "\0", () => "");
    for (const name of all) {
      if (!keyJobs.some(([file]) => file === name)) expect(withoutPassing(name, code(read(name))), name).not.toMatch(/GPG_PRIVATE_KEY|GPG_PASSPHRASE/);
    }
    for (const [name, yaml, id] of keyJobs) {
      const text = withoutPassing(name, code(yaml));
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
