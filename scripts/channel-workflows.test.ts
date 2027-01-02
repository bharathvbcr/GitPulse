// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { releaseArtifactNames } from "./check-release-assets.mjs";
import { ACTIONS, ALLOWED_RELEASE_REPOS, RELEASE_REPO } from "./publish-channel-manifests.mjs";
import { checkoutsPersistingCredentials, parseWorkflowYaml, unpinnedActions, workflowsMissingPermissions } from "./check-workflows.mjs";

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
/** GitHub runs a workflow under either extension. */
const isWorkflow = (name: string) => /\.ya?ml$/.test(name);
const all = readdirSync(dir).filter(isWorkflow);

/** The text of one top-level job. */
function job(yaml: string, id: string): string {
  const start = yaml.indexOf(`\n  ${id}:\n`);
  expect(start, `job ${id}`).toBeGreaterThan(-1);
  const rest = yaml.slice(start + 1);
  const next = rest.slice(1).search(/\n {2}[a-z][a-z-]*:\n/);
  return next === -1 ? rest : rest.slice(0, next + 1);
}

/**
 * The secrets sign-installers.yml reads. Its two callers pass exactly these, by
 * name: GitHub hands a called workflow an environment secret no other way.
 */
const PASSED = [
  "APPLE_CERTIFICATE",
  "APPLE_CERTIFICATE_PASSWORD",
  "APPLE_SIGNING_IDENTITY",
  "APPLE_INSTALLER_IDENTITY",
  "APPLE_INSTALLER_CERTIFICATE",
  "APPLE_INSTALLER_CERTIFICATE_PASSWORD",
  "APPLE_API_KEY",
  "APPLE_API_KEY_ID",
  "APPLE_API_ISSUER",
  "APPLE_ID",
  "APPLE_PASSWORD",
  "APPLE_TEAM_ID",
  "WINDOWS_SIGNING_CERT_BASE64",
  "WINDOWS_SIGNING_CERT_PASSWORD",
  "GPG_PRIVATE_KEY",
  "GPG_PASSPHRASE",
  "TAURI_SIGNING_PRIVATE_KEY",
  "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
];
const CALL_BLOCK = `    secrets:\n${PASSED.map((name) => `      ${name}: \${{ secrets.${name} }}\n`).join("")}`;
const DECLARED_BLOCK = `    secrets:\n${PASSED.map((name) => `      ${name}:\n        required: true\n`).join("")}`;

/**
 * `files` without the three blocks that may hand secrets on: each caller's in its
 * `sign` job, and the callee's declaration. A block that differs at all, stands
 * elsewhere or has a line more stays in, and is then a problem like any other.
 */
function withoutAllowedPassing(files: Readonly<Record<string, string>>): Record<string, string> {
  const out = { ...files };
  const drop = (text: string, before: string, block: string) => {
    const at = text.indexOf(before + block);
    if (at < 0) return text;
    const rest = text.slice(at + before.length + block.length).replace(/^\s*#.*\n/gm, "");
    return /^ {0,4}\S/.test(rest) ? text.slice(0, at + before.length) + text.slice(at + before.length + block.length) : text;
  };
  for (const file of ["release.yml", "nightly.yml"]) {
    if (!out[file]?.includes("\n  sign:\n")) continue;
    const sign = job(out[file], "sign");
    out[file] = out[file].replace(sign, () => drop(sign, "", CALL_BLOCK));
  }
  const callee = out["sign-installers.yml"];
  if (callee) out["sign-installers.yml"] = drop(callee, "  workflow_call:\n", DECLARED_BLOCK);
  return out;
}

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

/**
 * Every way `files` (path to YAML) lets the updater key out of KEY_JOBS. It
 * reads lines, not YAML, and allows only what it recognises: a mention in any
 * other shape or place is a problem.
 */
function signingKeyProblems(files: Readonly<Record<string, string>>): string[] {
  const problems: string[] = [];
  const seen = new Map<string, string[]>();
  const jobLines = new Map<string, string[]>();
  for (const [file, yaml] of Object.entries(withoutAllowedPassing(files))) {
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
      if (!/TAURI_SIGNING/i.test(line)) continue;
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

/**
 * Every job that has an environment, and the secrets it reads: exactly these.
 * A new name, or a new job with an environment, is added here or refused.
 */
const ENVIRONMENT_JOBS: Readonly<Record<string, readonly string[]>> = {
  "sign-installers.yml#sign-macos": PASSED.filter((name) => name.startsWith("APPLE_")),
  "sign-installers.yml#sign-windows": PASSED.filter((name) => name.startsWith("WINDOWS_")),
  "sign-installers.yml#sign": PASSED.filter((name) => /^(GPG|TAURI)_/.test(name)),
  "release.yml#sign-manifests": PASSED.filter((name) => /^(GPG|TAURI)_/.test(name)),
  "headless-release.yml#sign-checksums": PASSED.filter((name) => name.startsWith("GPG_")),
};

type Yaml = ReturnType<typeof parseWorkflowYaml>;

const field = (node: Yaml | undefined, key: string) => (node instanceof Map ? node.get(key) : undefined);
const value = (node: Yaml | undefined) => (node && !(node instanceof Map) && !Array.isArray(node) && node.kind === "scalar" ? node.value : undefined);

/** The `${{ }}` expressions in a value, or the whole of an `if:` written without them. Null when one never closes. */
function expressions(text: string, condition: boolean): string[] | null {
  if (condition && !text.includes("${{")) return [text];
  const found: string[] = [];
  for (let at = text.indexOf("${{"); at >= 0; at = text.indexOf("${{", at + 3)) {
    let end = at + 3;
    let quoted = false;
    while (end < text.length && (quoted || !text.startsWith("}}", end))) {
      if (text[end] === "'") quoted = !quoted;
      end += 1;
    }
    if (end >= text.length) return null;
    found.push(text.slice(at + 3, end));
  }
  return found;
}

/**
 * The secrets an expression names, upper-cased because GitHub ignores their
 * case, and whether it takes the `secrets` object any other way (`secrets.*`,
 * `secrets[...]`, `toJSON(secrets)`, `join(secrets...)`).
 */
function secretsIn(expression: string): { names: string[]; whole: boolean } {
  const bare = expression.replace(/'(?:[^']|'')*'/g, "''");
  const names: string[] = [];
  let whole = false;
  for (const use of bare.matchAll(/(?<![\w.-])secrets(?![\w-])/gi)) {
    const name = /^\s*\.\s*([A-Za-z_]\w*)/.exec(bare.slice(use.index + use[0].length))?.[1];
    if (name) names.push(name.toUpperCase());
    else whole = true;
  }
  return { names, whole };
}

/** Whether a `secrets:` key is one of the three that may hand secrets on, holding exactly what it may. */
function allowedPassing(file: string, path: readonly string[], node: Yaml, root: Yaml): boolean {
  if (!(node instanceof Map) || [...node.keys()].sort().join() !== [...PASSED].sort().join()) return false;
  if (file === "sign-installers.yml" && path.join(".") === "on.workflow_call") {
    return PASSED.every((name) => {
      const declared = node.get(name);
      return declared instanceof Map && declared.size === 1 && value(declared.get("required")) === "true";
    });
  }
  return (
    (file === "release.yml" || file === "nightly.yml") &&
    path.join(".") === "jobs.sign" &&
    value(field(field(field(root, "jobs"), "sign"), "uses")) === "./.github/workflows/sign-installers.yml" &&
    PASSED.every((name) => value(node.get(name)) === `\${{ secrets.${name} }}`)
  );
}

/**
 * Every way `files` lets a secret reach something that is not listed for it,
 * judged on the parsed YAML. What the parser cannot read (anchors, aliases,
 * tags, `?` keys, mappings in braces) is a problem, not a pass.
 */
function secretProblems(files: Readonly<Record<string, string>>): string[] {
  const problems: string[] = [];
  const read = new Map<string, Set<string>>();
  for (const [file, yaml] of Object.entries(files)) {
    let root: Yaml;
    try {
      root = parseWorkflowYaml(yaml);
    } catch (error) {
      problems.push(`cannot be judged: ${file}: ${(error as Error).message}`);
      continue;
    }
    const walk = (node: Yaml, path: string[]) => {
      const job = path[0] === "jobs" && path.length > 1 ? path[1] : "(outside jobs)";
      if (node instanceof Map) {
        for (const [key, child] of node) {
          if (key.includes("\\")) problems.push(`cannot be judged: ${file} ${job}: an escape in the key ${key}`);
          if (key.toLowerCase() !== "secrets") walk(child, [...path, key]);
          else if (!allowedPassing(file, path, child, root)) {
            problems.push(`secrets passed between workflows: ${file} ${job}`);
            walk(child, [...path, key]);
          }
        }
        return;
      }
      if (Array.isArray(node)) {
        node.forEach((child, index) => walk(child, [...path, String(index)]));
        return;
      }
      const text = node.kind === "scalar" ? node.value : node.text;
      if (node.kind === "flow") {
        const outside = text.replace(/\$\{\{.*?\}\}/g, "");
        if (outside !== "{}" && /[{\\]/.test(outside)) {
          problems.push(`secrets passed between workflows: ${file} ${job}, or may be: braces or escapes this test cannot judge`);
        }
      } else if ((!node.quoted && /^\?(\s|$)/.test(text)) || (node.quoted && text.includes("\\U"))) {
        problems.push(`cannot be judged: ${file} ${job}: ${text.slice(0, 40)}`);
      }
      const found = expressions(text, path.at(-1) === "if");
      if (!found) {
        problems.push(`cannot be judged: ${file} ${job}: an expression never closes`);
        return;
      }
      for (const { names, whole } of found.map(secretsIn)) {
        if (whole) problems.push(`secrets read without naming one: ${file} ${job}`);
        if ((whole || names.length > 0) && path.includes("outputs")) problems.push(`a secret put in an output: ${file}`);
        for (const name of names) {
          const key = `${file}#${job}`;
          read.set(key, (read.get(key) ?? new Set()).add(name));
          if (PASSED.includes(name) && !ENVIRONMENT_JOBS[key]?.includes(name)) {
            problems.push(`${name} read outside the jobs listed for it: ${file} ${job}`);
          }
        }
      }
    };
    walk(root, []);
    const jobs = field(root, "jobs");
    for (const [id, block] of jobs instanceof Map ? jobs : []) {
      const key = `${file}#${id}`;
      const environment = field(block, "environment");
      if (environment !== undefined && !ENVIRONMENT_JOBS[key]) problems.push(`${file} ${id} has an environment and is not on the list`);
      if (ENVIRONMENT_JOBS[key] && value(environment) !== "release-signing") problems.push(`${file} ${id} is outside the release-signing environment`);
    }
  }
  for (const [key, listed] of Object.entries(ENVIRONMENT_JOBS)) {
    const names = read.get(key) ?? new Set<string>();
    const extra = [...names].filter((name) => !listed.includes(name));
    const missing = listed.filter((name) => !names.has(name));
    if (extra.length > 0) problems.push(`${key} reads names not on its list: ${extra.join(", ")}`);
    if (missing.length > 0) problems.push(`${key} does not read: ${missing.join(", ")}`);
  }
  return problems;
}

/** `defaults.run.shell`, which would replace the shell a refusal step fails in. */
function defaultShellProblems(root: Yaml): string[] {
  const jobs = field(root, "jobs");
  return [["the workflow", root] as const, ...(jobs instanceof Map ? jobs : [])]
    .filter(([, node]) => field(field(field(node, "defaults"), "run"), "shell") !== undefined)
    .map(([id]) => `${id} sets defaults.run.shell`);
}

/** A condition that lets a job start after one it needs has failed. */
const bypasses = (block: Yaml) => /\b(always|cancelled|failure)\s*\(/i.test(value(field(block, "if")) ?? "");

/** The job ids `needs:` names. */
function neededBy(block: Yaml): string[] {
  const needs = field(block, "needs");
  if (!needs || needs instanceof Map || Array.isArray(needs)) return [];
  const text = needs.kind === "scalar" ? needs.value : needs.text.slice(1, -1);
  return text.split(",").map((id) => id.trim()).filter(Boolean);
}

/** Every way a job's refusal step could be skipped, ignored or fed something else. */
function refusalStepProblems(block: Yaml | undefined, name: string): string[] {
  const problems: string[] = [];
  const steps = field(block, "steps");
  const first = Array.isArray(steps) ? steps[0] : undefined;
  if (value(field(first, "name")) !== name) problems.push("another ref is not refused first");
  const env = field(first, "env");
  if (!(env instanceof Map) || env.size !== 1 || value(env.get("REF"))?.trim() !== "${{ github.ref }}") problems.push("the refusal does not read github.ref alone");
  for (const key of ["if", "continue-on-error", "shell"]) {
    if (field(first, key) !== undefined) problems.push(`the refusal has ${key}`);
  }
  if (field(block, "continue-on-error") !== undefined) problems.push("the refusing job has continue-on-error");
  return problems;
}

const RELEASE_REFUSAL = "Refuse A Run That Is Not On The Tag";
const ON_THE_TAG = "github.ref == format('refs/tags/{0}', inputs.tag || github.ref_name)";

/** Whether a `permissions:` value can write. What cannot be read counts as writing. */
function canWrite(permissions: Yaml | undefined): boolean {
  if (permissions === undefined) return false;
  if (permissions instanceof Map) return [...permissions.values()].some((scope) => !["read", "none"].includes(value(scope) ?? ""));
  if (Array.isArray(permissions)) return true;
  return permissions.kind === "scalar" ? permissions.value !== "read-all" : permissions.text !== "{}";
}

/** Every way release.yml could write or sign from a ref other than the tag it releases. */
function releaseRefProblems(yaml: string): string[] {
  const root = parseWorkflowYaml(yaml);
  const jobs = field(root, "jobs");
  if (!(jobs instanceof Map)) return ["no jobs"];
  const preflight = jobs.get("preflight");
  const problems = [...defaultShellProblems(root), ...refusalStepProblems(preflight, RELEASE_REFUSAL)];
  // The refusal compares with this, so it has to be the tag the conditions name.
  if (value(field(field(root, "env"), "RELEASE_TAG")) !== "${{ inputs.tag || github.ref_name }}" || field(preflight, "env") !== undefined) {
    problems.push("preflight compares with something other than the released tag");
  }
  if (field(preflight, "if") !== undefined || neededBy(preflight ?? root).length > 0) problems.push("preflight can be skipped");
  for (const [id, block] of jobs) {
    if (id === "preflight") continue;
    if (!neededBy(block).includes("preflight")) problems.push(`${id} does not wait for preflight`);
    const guarded =
      field(block, "environment") !== undefined ||
      value(field(block, "uses")) === "./.github/workflows/sign-installers.yml" ||
      canWrite(field(block, "permissions") ?? field(root, "permissions"));
    const condition = value(field(block, "if"));
    const allowed = id === "verify" ? `always() && ${ON_THE_TAG}` : ON_THE_TAG;
    if (guarded && condition !== allowed) problems.push(`${id} can write or sign without being on the tag`);
    if (!guarded && bypasses(block)) problems.push(`${id} runs after a failed preflight`);
  }
  return problems;
}

/** Every way nightly.yml could sign from a ref other than main. */
function nightlyRefProblems(yaml: string): string[] {
  const problems: string[] = [];
  const jobs = field(parseWorkflowYaml(yaml), "jobs");
  if (!(jobs instanceof Map)) return ["no jobs"];
  const condition = "${{ github.ref == 'refs/heads/main' }}";
  problems.push(...defaultShellProblems(parseWorkflowYaml(yaml)));
  // tag writes, build compiles what gets signed: neither may start past a failed or skipped plan.
  const tag = jobs.get("tag");
  if (value(field(tag, "if")) !== "${{ needs.plan.outputs.skip == 'false' }}" || !neededBy(tag ?? jobs).includes("plan")) problems.push("tag can start without the plan's go-ahead");
  const build = jobs.get("build");
  if (field(build, "if") !== undefined || !neededBy(build ?? jobs).includes("tag")) problems.push("build can start without tag");
  for (const [id, block] of jobs) {
    // cleanup runs after failures, and only for a run whose plan said to cut.
    if (id !== "cleanup" && bypasses(block)) problems.push(`${id} runs after a failure`);
    const signs = value(field(block, "uses")) === "./.github/workflows/sign-installers.yml" || field(block, "environment") !== undefined;
    if (signs && value(field(block, "if")) !== condition) problems.push(`${id} can sign without being on main`);
  }
  if (!jobs.has("sign")) problems.push("no sign job");
  const plan = jobs.get("plan");
  problems.push(...refusalStepProblems(plan, "Refuse Every Ref But main"));
  return problems;
}

/** The script of the refusal step, as written. */
function refusalScript(): string {
  const steps = field(field(field(parseWorkflowYaml(nightly), "jobs"), "plan"), "steps");
  return value(field(Array.isArray(steps) ? steps[0] : undefined, "run")) ?? "";
}

/** The platform signing secrets, by the one job of sign-installers.yml that may read them. */
const PLATFORM_JOBS = [
  { prefix: "APPLE_", job: "sign-macos" },
  { prefix: "WINDOWS_SIGNING_", job: "sign-windows" },
];

/** Every way `files` lets an Apple or Windows signing secret out of its job. */
function platformSecretProblems(files: Readonly<Record<string, string>>): string[] {
  const problems: string[] = [];
  const stripped = withoutAllowedPassing(files);
  for (const { prefix, job: id } of PLATFORM_JOBS) {
    const own = code(job(stripped["sign-installers.yml"], id));
    for (const [file, yaml] of Object.entries(stripped)) {
      const elsewhere = file === "sign-installers.yml" ? code(yaml).replace(own, "") : code(yaml);
      if (elsewhere.includes(prefix)) problems.push(`${prefix} secrets named outside ${id}: ${file}`);
    }
    const read = [...own.matchAll(new RegExp(`\\bsecrets\\.(${prefix}\\w+)`, "g"))].map((found) => found[1]);
    const wanted = PASSED.filter((name) => name.startsWith(prefix));
    if ([...read].sort().join() !== [...wanted].sort().join()) problems.push(`${id} does not read each ${prefix} secret once`);
    if (!own.includes("\n    environment: release-signing\n")) problems.push(`${id} is outside the release-signing environment`);
  }
  return problems;
}

/** Every workflow and composite action of this repository, by path under .github. */
function githubYaml(): Record<string, string> {
  const actions = new URL("../.github/actions/", import.meta.url);
  return Object.fromEntries([
    ...all.map((name) => [name, read(name)]),
    ...readdirSync(actions).map((name) => {
      const manifest = ["action.yml", "action.yaml"].map((file) => new URL(`${name}/${file}`, actions)).find((url) => existsSync(url));
      return [`actions/${name}`, manifest ? readFileSync(manifest, "utf8") : ""];
    }),
  ]);
}

describe("the signing key", () => {
  it("is read by exactly two jobs, both read-only in the release-signing environment, and by one step of each", () => {
    expect(all.length).toBeGreaterThan(10);
    expect(signingKeyProblems(githubYaml())).toEqual([]);
    expect(secretProblems(githubYaml())).toEqual([]);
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
    ["a caller inherits every secret", jobOf("release.yml", "release", (j) => j.replace("    with:\n", "    secrets: inherit\n    with:\n")), /secrets passed between workflows: release\.yml release/],
    ["a caller passes the key by name", jobOf("nightly.yml", "build", (j) => j.replace("    with:\n", "    secrets:\n      key: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n    with:\n")), /secrets passed between workflows: nightly\.yml build/],
    ["the called workflow declares a secret", (f) => ({ ...f, "build-installers.yml": f["build-installers.yml"].replace("  workflow_call:\n", "  workflow_call:\n    secrets:\n      key:\n        required: true\n") }), /secrets passed between workflows: build-installers\.yml \(outside jobs\)/],
    ["a caller turns the list into inherit", jobOf("release.yml", "sign", (j) => j.replace(CALL_BLOCK, "    secrets: inherit\n")), /secrets passed between workflows: release\.yml sign/],
    ["a caller passes another name too", jobOf("nightly.yml", "sign", (j) => j.replace(CALL_BLOCK, () => `${CALL_BLOCK}      OTHER: \${{ secrets.OTHER }}\n`)), /secrets passed between workflows: nightly\.yml sign/],
    ["a caller passes a name under another", jobOf("release.yml", "sign", (j) => j.replace("secrets.GPG_PASSPHRASE }}", "secrets.GITHUB_TOKEN }}")), /secrets passed between workflows: release\.yml sign/],
    ["a caller passes a plain value", jobOf("release.yml", "sign", (j) => j.replace("${{ secrets.APPLE_ID }}", "someone@example.com")), /secrets passed between workflows: release\.yml sign/],
    ["another job passes the same list", jobOf("release.yml", "publish", (j) => j.replace("    steps:\n", () => `${CALL_BLOCK}    steps:\n`)), /secrets passed between workflows: release\.yml publish/],
    ["the called workflow declares one more", (f) => ({ ...f, "sign-installers.yml": f["sign-installers.yml"].replace(DECLARED_BLOCK, () => `${DECLARED_BLOCK}      OTHER:\n        required: false\n`) }), /secrets passed between workflows: sign-installers\.yml/],
    ["the called workflow returns one", (f) => ({ ...f, "sign-installers.yml": f["sign-installers.yml"].replace("${{ jobs.sign-windows.outputs.windows_authenticode }}", "${{ secrets.GPG_PASSPHRASE }}") }), /a secret put in an output: sign-installers\.yml/],
    ["a job on one line inherits", (f) => ({ ...f, "extra.yaml": "on: push\njobs:\n  x: { uses: ./.github/workflows/sign-installers.yml, secrets: inherit }\n" }), /secrets passed between workflows: extra\.yaml/],
    ["a job on one line, the key first", (f) => ({ ...f, "extra.yml": "on: push\njobs:\n  x: {secrets: inherit, uses: ./.github/workflows/sign-installers.yml}\n" }), /secrets passed between workflows: extra\.yml/],
    ["every secret is dumped", jobOf("release.yml", "publish", (j) => j.replace("    steps:\n", "    steps:\n      - name: x\n        env:\n          ALL: ${{ toJSON(secrets) }}\n")), /secrets read without naming one/],
  ];
  it.each(mutations)("refuses a copy where %s", (_name, mutate, reason) => {
    const files = githubYaml();
    const mutated = mutate(files);
    expect(Object.keys(mutated).some((name) => mutated[name] !== files[name]), "the mutation changed nothing").toBe(true);
    expect([...signingKeyProblems(mutated), ...secretProblems(mutated)].join("\n")).toMatch(reason);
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

  it("is read from either extension", () => {
    expect(["a.yml", "a.yaml", "a.md", "a.yml.bak"].filter(isWorkflow)).toEqual(["a.yml", "a.yaml"]);
  });

  const withStep = (file: string, id: string, line: string) =>
    jobOf(file, id, (j) => j.replace("    steps:\n", () => `    steps:\n      - name: x\n        env:\n          X: ${line}\n`));
  const extra = (body: string) => (files: Record<string, string>) => ({ ...files, "extra.yml": `on: push\njobs:\n  x:\n${body}` });
  const step = (expression: string) => extra(`    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          X: ${expression}\n`);
  const refusals: [string, (files: Record<string, string>) => Record<string, string>, RegExp][] = [
    ...["APPLE_ID", "WINDOWS_SIGNING_CERT_PASSWORD", "GPG_PASSPHRASE", "TAURI_SIGNING_PRIVATE_KEY"].flatMap((name): typeof refusals => [
      [`${name} is read by another job`, withStep("release.yml", "publish", `\${{ secrets.${name} }}`), new RegExp(`${name} read outside the jobs listed for it: release\\.yml publish`)],
      [`${name} is read in lower case`, step(`\${{ secrets.${name.toLowerCase()} }}`), new RegExp(`${name} read outside the jobs listed for it: extra\\.yml x`)],
      [`${name} is read as SECRETS in mixed case`, step(`\${{ Secrets.${name[0]}${name.slice(1).toLowerCase()} }}`), new RegExp(`${name} read outside`)],
    ]),
    ["every value is taken with a star", step("${{ join(secrets.*, ',') }}"), /secrets read without naming one/],
    ["the object is joined", step("${{ join(secrets) }}"), /secrets read without naming one/],
    ["the object is formatted", step("${{ format('{0}', secrets) }}"), /secrets read without naming one/],
    ["the object is indexed", step("${{ secrets [matrix.name] }}"), /secrets read without naming one/],
    ["a condition takes the object without braces", extra("    if: contains(toJSON(secrets), 'x')\n    runs-on: ubuntu-latest\n"), /secrets read without naming one/],
    ["a string holding braces hides the object", step("${{ format('}}', toJSON(secrets)) }}"), /secrets read without naming one/],
    ["a name is split over two lines of a quoted value", step('"${{ sec\\\n            rets.GPG_PASSPHRASE }}"'), /GPG_PASSPHRASE read outside the jobs listed for it: extra\.yml x/],
    ["an expression never closes", step("${{ secrets.X"), /cannot be judged/],
    ["the key is escaped", extra('    uses: ./.github/workflows/sign-installers.yml\n    "s\\x65crets": inherit\n'), /secrets passed between workflows: extra\.yml x/],
    ["the key is escaped a way the parser does not decode", extra('    uses: ./.github/workflows/sign-installers.yml\n    "s\\U00000065crets": inherit\n'), /an escape in the key/],
    ["the key is quoted and in capitals", extra("    uses: ./.github/workflows/sign-installers.yml\n    'Secrets': inherit\n"), /secrets passed between workflows: extra\.yml x/],
    ["the key has an anchor", extra("    uses: ./.github/workflows/sign-installers.yml\n    &a secrets: inherit\n"), /cannot be judged: extra\.yml/],
    ["the key has a tag", extra("    uses: ./.github/workflows/sign-installers.yml\n    !!str secrets: inherit\n"), /cannot be judged: extra\.yml/],
    ["the key follows a question mark", extra("    uses: ./.github/workflows/sign-installers.yml\n    ? secrets\n    : inherit\n"), /cannot be judged: extra\.yml/],
    ["the question mark comes first", extra("    ? secrets\n    : inherit\n"), /cannot be judged: extra\.yml/],
    ["the value is an alias", extra("    uses: ./.github/workflows/sign-installers.yml\n    secrets: *all\n"), /cannot be judged: extra\.yml/],
    ["a listed job reads a new name", jobOf("sign-installers.yml", "sign", (j) => j.replace("secrets.GPG_PASSPHRASE }}", "secrets.GPG_PASSPHRASE }}${{ secrets.NEW_ONE }}")), /sign-installers\.yml#sign reads names not on its list: NEW_ONE/],
    ["a listed job stops reading one", jobOf("sign-installers.yml", "sign-windows", (j) => j.replaceAll("secrets.WINDOWS_SIGNING_CERT_PASSWORD", "env.P")), /sign-windows does not read: WINDOWS_SIGNING_CERT_PASSWORD/],
    ["a declared secret changes whether it is required", (f) => ({ ...f, "sign-installers.yml": f["sign-installers.yml"].replace("      GPG_PASSPHRASE:\n        required: true\n", "      GPG_PASSPHRASE:\n        required: false\n") }), /secrets passed between workflows: sign-installers\.yml/],
    ["the list is passed to another workflow", jobOf("release.yml", "sign", (j) => j.replace("./.github/workflows/sign-installers.yml", "./.github/workflows/build-installers.yml")), /secrets passed between workflows: release\.yml sign/],
    ["a value hides an escape the parser does not decode", step('"${{ \\U00000073ecrets.X }}"'), /cannot be judged: extra\.yml x/],
    ["a new job has an environment", extra("    environment: release-signing\n    runs-on: ubuntu-latest\n"), /extra\.yml x has an environment and is not on the list/],
    ["a listed job loses its environment", jobOf("sign-installers.yml", "sign-macos", (j) => j.replace("    environment: release-signing\n", "")), /sign-macos is outside the release-signing environment/],
  ];
  it.each(refusals)("refuses a copy where %s", (_name, mutate, reason) => {
    const files = githubYaml();
    const mutated = mutate(files);
    expect(Object.keys(mutated).some((name) => mutated[name] !== files[name]), "the mutation changed nothing").toBe(true);
    expect(secretProblems(mutated).join("\n")).toMatch(reason);
  });

  it("keeps the Apple and Windows secrets to their own signing jobs", () => {
    expect(platformSecretProblems(githubYaml())).toEqual([]);
  });

  const move = (file: string, edit: (text: string) => string) => {
    const files = githubYaml();
    const changed = edit(files[file]);
    expect(changed, "the mutation changed nothing").not.toBe(files[file]);
    return platformSecretProblems({ ...files, [file]: changed }).join("\n");
  };
  it("refuses a copy that lets one of them out", () => {
    const apple = "        env:\n          APPLE_PASSWORD: ${{ secrets.APPLE_PASSWORD }}\n";
    const windows = "        env:\n          WINDOWS_SIGNING_CERT_BASE64: ${{ secrets.WINDOWS_SIGNING_CERT_BASE64 }}\n";
    expect(move("release.yml", (y) => y.replace("      - name: Setup Bun\n", () => `      - name: Setup Bun\n${apple}`))).toContain("APPLE_ secrets named outside sign-macos: release.yml");
    expect(move("nightly.yml", (y) => `${y}\n  extra:\n    steps:\n      - name: x\n${windows}`)).toContain("WINDOWS_SIGNING_ secrets named outside sign-windows: nightly.yml");
    expect(move("sign-installers.yml", (y) => `${y}\n  extra:\n    steps:\n      - name: x\n${apple}`)).toContain("APPLE_ secrets named outside sign-macos: sign-installers.yml");
    expect(move("sign-installers.yml", (y) => y.replace("    environment: release-signing\n", ""))).toContain("sign-macos is outside the release-signing environment");
  });

  // The parsed reader keeps a set of names, so it cannot count. This one can.
  it("refuses a second read of the same platform secret in its own job", () => {
    const again = "      - name: x\n        env:\n          P: ${{ secrets.APPLE_PASSWORD }}\n";
    expect(move("sign-installers.yml", (y) => y.replace("      - name: Download Built macOS Installers\n", () => `${again}      - name: Download Built macOS Installers\n`))).toContain("sign-macos does not read each APPLE_ secret once");
  });

  it("is passed by both callers of the signing workflow, by the names it reads and no others", () => {
    for (const name of ["build-installers.yml", "channel-manifests.yml"]) {
      expect(code(read(name)), name).not.toMatch(/^\s*secrets:/m);
    }
    for (const caller of [release, nightly]) {
      const mention = job(caller, "sign");
      expect(mention).toContain(CALL_BLOCK);
      expect(mention).toContain("uses: ./.github/workflows/sign-installers.yml");
      expect(mention).toContain("contents: read");
      expect(mention).toMatch(/tag: \$\{\{ [^}]*(tag|ref_name)[^}]* \}\}/);
    }
    expect(sign).toContain(`  workflow_call:\n${DECLARED_BLOCK}`);
    const readThere = new Set([...code(sign).matchAll(/\bsecrets\.(\w+)/g)].map((found) => found[1]));
    expect([...readThere].sort()).toEqual([...PASSED].sort());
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

  it("keeps the GPG release key to the three read-only signing jobs", () => {
    const headless = read("headless-release.yml");
    const keyJobs = [
      ["sign-installers.yml", sign, "sign"],
      ["release.yml", release, "sign-manifests"],
      ["headless-release.yml", headless, "sign-checksums"],
    ] as const;
    const files = withoutAllowedPassing(githubYaml());
    for (const name of all) {
      if (!keyJobs.some(([file]) => file === name)) expect(code(files[name]), name).not.toMatch(/GPG_PRIVATE_KEY|GPG_PASSPHRASE/);
    }
    for (const [name, , id] of keyJobs) {
      const yaml = files[name];
      const text = code(yaml);
      expect(text.replace(code(job(yaml, id)), ""), `${name} outside its ${id} job`).not.toMatch(/secrets\.GPG_/);
      expect([...text.matchAll(/secrets\.GPG_\w+/g)].map((m) => m[0]).sort(), name).toEqual(["secrets.GPG_PASSPHRASE", "secrets.GPG_PRIVATE_KEY"]);
    }
    const headlessSign = job(headless, "sign-checksums");
    expect(headlessSign).toContain("environment: release-signing");
    expect(headlessSign).toContain("permissions:\n      contents: read");
    expect(code(headlessSign)).not.toMatch(/contents: write|packages: write|TAURI_SIGNING/);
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

describe("release.yml runs only on the tag it releases", () => {
  it("refuses any other ref in preflight, and each job that writes or signs carries the condition itself", () => {
    expect(releaseRefProblems(release)).toEqual([]);
  });

  const inJob = (id: string, edit: (text: string) => string) => (y: string) => {
    const before = job(y, id);
    return y.replace(before, () => edit(before));
  };
  const condition = `    if: ${ON_THE_TAG}\n`;
  const first = `      - name: ${RELEASE_REFUSAL}\n`;
  const refusals: [string, (yaml: string) => string][] = [
    ...["prepare", "sign", "publish", "attest", "sign-manifests"].flatMap((id): typeof refusals => [
      [`${id} has no condition`, inJob(id, (j) => j.replace(condition, ""))],
      [`${id} accepts any tag`, inJob(id, (j) => j.replace(condition, "    if: startsWith(github.ref, 'refs/tags/')\n"))],
      [`${id} runs whatever failed`, inJob(id, (j) => j.replace(condition, `    if: always() || ${ON_THE_TAG}\n`))],
    ]),
    ["verify drops the tag", inJob("verify", (j) => j.replace(`always() && ${ON_THE_TAG}`, "always()"))],
    ["a build job gets a write token", inJob("headless-cli", (j) => j.replace("      contents: read\n", "      contents: write\n"))],
    ["a build job gets an environment", inJob("headless-suite", (j) => j.replace("    permissions:\n", "    environment: release-signing\n    permissions:\n"))],
    ["a build job runs whatever failed", inJob("headless-cli", (j) => j.replace("    needs: [preflight]\n", "    needs: [preflight]\n    if: ${{ !cancelled() }}\n"))],
    ["a build job runs whatever failed, in capitals", inJob("headless-cli", (j) => j.replace("    needs: [preflight]\n", "    needs: [preflight]\n    if: ${{ ALWAYS() }}\n"))],
    ["a build job does not wait", inJob("release", (j) => j.replace("    needs: [preflight]\n", ""))],
    ["the workflow can write", (y) => y.replace("permissions:\n  contents: read\n", "permissions: write-all\n").replace("    permissions:\n      contents: read\n    uses:", "    uses:")],
    ["the refusal is gone", (y) => y.replace(first, "      - name: Something Else\n")],
    ["the refusal may fail and go on", (y) => y.replace(first, `${first}        continue-on-error: true\n`)],
    ["the refusal is conditional", (y) => y.replace(first, `${first}        if: github.event_name == 'push'\n`)],
    ["the refusal picks its own shell", (y) => y.replace(first, `${first}        shell: bash {0} || true\n`)],
    ["the refusal is told the ref", (y) => y.replace("          REF: ${{ github.ref }}\n", "          REF: ${{ github.ref }}\n          RELEASE_TAG: ${{ github.ref_name }}\n")],
    ["the released tag is the run's own", (y) => y.replace("  RELEASE_TAG: ${{ inputs.tag || github.ref_name }}\n", "  RELEASE_TAG: ${{ github.ref_name }}\n")],
    ["preflight renames the released tag", inJob("preflight", (j) => j.replace("    runs-on:", "    env:\n      RELEASE_TAG: ${{ github.ref_name }}\n    runs-on:"))],
    ["preflight may fail and go on", inJob("preflight", (j) => j.replace("    runs-on:", "    continue-on-error: true\n    runs-on:"))],
    ["preflight is conditional", inJob("preflight", (j) => j.replace("    runs-on:", "    if: github.event_name == 'push'\n    runs-on:"))],
    ["the workflow picks a shell", (y) => y.replace("\njobs:\n", "\ndefaults:\n  run:\n    shell: bash {0} || true\n\njobs:\n")],
    ["a job picks a shell", inJob("preflight", (j) => j.replace("    runs-on:", "    defaults:\n      run:\n        shell: sh\n    runs-on:"))],
  ];
  it.each(refusals)("refuses a copy where %s", (_name, mutate) => {
    const changed = mutate(release);
    expect(changed, "the mutation changed nothing").not.toBe(release);
    expect(releaseRefProblems(changed)).not.toEqual([]);
  });

  // Git Bash is not promised on Windows.
  it.skipIf(process.platform === "win32").each([
    ["refs/tags/v0.2.0-beta.2", "v0.2.0-beta.2", 0],
    ["refs/heads/main", "v0.2.0-beta.2", 1],
    ["refs/heads/v0.2.0-beta.2", "v0.2.0-beta.2", 1],
    ["refs/tags/v0.2.0-beta.1", "v0.2.0-beta.2", 1],
    ["refs/tags/v0.2.0-beta.2", "V0.2.0-beta.2", 1],
    ["refs/tags/v0.2.0-beta.2", "*", 1],
    ["refs/tags/v0.2.0-beta.2", "", 1],
  ] as const)("the refusal step, on %j releasing %j, exits %i", (ref, tag, status) => {
    const steps = field(field(field(parseWorkflowYaml(release), "jobs"), "preflight"), "steps");
    const script = value(field(Array.isArray(steps) ? steps[0] : undefined, "run")) ?? "";
    const result = spawnSync("bash", ["--noprofile", "--norc", "-eo", "pipefail", "-c", script], {
      encoding: "utf8", timeout: 30_000, env: { ...process.env, REF: ref, RELEASE_TAG: tag },
    });
    expect(result.status, result.stderr).toBe(status);
    if (status !== 0) expect(result.stdout).toContain("::error::");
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
    const canonicalRepo = "bharathvbcr/WayLode";
    const canonicalUrl = `https://github.com/${canonicalRepo}`;

    // release.yml publishes all assets to github.repository (bharathvbcr/WayLode).
    for (const id of ["prepare", "publish", "attest", "sign-manifests", "verify"]) {
      expect(job(release, id), `release.yml job ${id}`).toContain("GH_REPO: ${{ github.repository }}");
    }

    // channel-manifests.yml defaults both workflow_dispatch input and job GH_REPO to bharathvbcr/WayLode.
    expect(manifests).toMatch(/\n\s+repo:\n[\s\S]*?\n\s+default:\s*bharathvbcr\/WayLode\n/);
    expect(manifests).toContain(`GH_REPO: \${{ inputs.repo || '${canonicalRepo}' }}`);

    // scripts/publish-channel-manifests.mjs defaults RELEASE_REPO to bharathvbcr/WayLode while allowlisting waylode-releases.
    expect(RELEASE_REPO).toBe(canonicalRepo);
    expect(ALLOWED_RELEASE_REPOS).toContain(canonicalRepo);
    expect(ALLOWED_RELEASE_REPOS).toContain("bharathvbcr/waylode-releases");

    // src-tauri/tauri.conf.json points all updater endpoints at bharathvbcr/WayLode.
    const tauriConf = JSON.parse(
      readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"),
    ) as { plugins?: { updater?: { endpoints?: string[] } } };
    const endpoints = tauriConf.plugins?.updater?.endpoints ?? [];
    expect(endpoints.length).toBeGreaterThanOrEqual(4);
    for (const endpoint of endpoints) {
      expect(endpoint.startsWith(`${canonicalUrl}/releases/download/update-channels/`), endpoint).toBe(true);
    }

    // src-tauri/src/desktop/updater.rs resolves REPOSITORY_URL to https://github.com/bharathvbcr/WayLode.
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

    // The signature checks compare the address as text, so every copy has the same spelling.
    const copies: Record<string, string> = {
      "distribution/install.sh": `REPO="\${WAYLODE_REPO:-${canonicalRepo}}"`,
      "distribution/install.ps1": `{ $env:WAYLODE_REPO } else { "${canonicalRepo}" }`,
      "distribution/homebrew/waylode.rb": `url "${canonicalUrl}/releases/download/`,
      "scripts/sign-manifest.mjs": `repo = "${canonicalRepo}"`,
      "src-tauri/src/github/upstream.rs": `const UPSTREAM_SLUG: &str = "${canonicalRepo}";`,
      "src-tauri/src/desktop/bridge_migration.rs": `"${canonicalUrl}/releases"`,
      "src-tauri/src/agent_connect.rs": `marketplace add ${canonicalRepo}"`,
      "src/lib/updates/repoUrl.ts": `REPOSITORY_URL = "${canonicalUrl}"`,
    };
    for (const [file, text] of Object.entries(copies)) {
      const source = readFileSync(new URL(`../${file}`, import.meta.url), "utf8");
      expect(source, file).toContain(text);
      expect(source, file).not.toContain("bharathvbcr/GitPulse");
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

  it("can sign only on main: plan refuses every other ref first, and sign has its own condition", () => {
    expect(nightlyRefProblems(nightly)).toEqual([]);
  });

  const condition = "    if: ${{ github.ref == 'refs/heads/main' }}\n";
  const refusal = () => nightly.slice(nightly.indexOf("      - name: Refuse Every Ref But main\n"), nightly.indexOf("      # Always the default branch"));
  it.each<[string, (yaml: string) => string]>([
    ["sign has no condition", (y) => y.replace(condition, "")],
    ["sign accepts tags", (y) => y.replace(condition, "    if: ${{ startsWith(github.ref, 'refs/') }}\n")],
    ["sign runs whatever failed", (y) => y.replace(condition, "    if: ${{ always() || github.ref == 'refs/heads/main' }}\n")],
    ["a second job signs without it", (y) => `${y}\n  again:\n    needs: [plan]\n    uses: ./.github/workflows/sign-installers.yml\n`],
    ["the refusal is gone", (y) => y.replace(refusal(), "")],
    ["the refusal comes after the checkout", (y) => y.replace(refusal(), "").replace("      - name: Setup Node.js\n", () => `${refusal()}      - name: Setup Node.js\n`)],
    ["the refusal may fail and go on", (y) => y.replace("      - name: Refuse Every Ref But main\n", "      - name: Refuse Every Ref But main\n        continue-on-error: true\n")],
    ["the refusal is conditional", (y) => y.replace("      - name: Refuse Every Ref But main\n", "      - name: Refuse Every Ref But main\n        if: github.event_name == 'schedule'\n")],
    ["the refusal picks its own shell", (y) => y.replace("      - name: Refuse Every Ref But main\n", "      - name: Refuse Every Ref But main\n        shell: bash {0} || true\n")],
    ["plan may fail and go on", (y) => y.replace("    name: Plan\n", "    name: Plan\n    continue-on-error: true\n")],
    ["the sign job goes by another name", (y) => y.replace("\n  sign:\n", "\n  signing:\n")],
    ["the refusal reads something else", (y) => y.replace("REF: ${{ github.ref }}", "REF: refs/heads/main")],
  ])("refuses a copy where %s", (_name, mutate) => {
    const changed = mutate(nightly);
    expect(changed, "the mutation changed nothing").not.toBe(nightly);
    expect(nightlyRefProblems(changed)).not.toEqual([]);
  });

  // Git Bash is not promised on Windows.
  it.skipIf(process.platform === "win32").each([
    ["refs/heads/main", 0],
    ["refs/tags/v0.2.0-beta.2", 1],
    ["refs/tags/main", 1],
    ["refs/heads/main-2", 1],
    ["refs/heads/feature", 1],
    ["", 1],
  ] as const)("the refusal step, run on %j, exits %i and says why", (ref, status) => {
    const result = spawnSync("bash", ["--noprofile", "--norc", "-eo", "pipefail", "-c", refusalScript()], {
      encoding: "utf8", timeout: 30_000, env: { ...process.env, REF: ref },
    });
    expect(result.status, result.stderr).toBe(status);
    if (status !== 0) expect(result.stdout).toContain("::error::");
  });

  it.each<[string, (yaml: string) => string]>([
    ["tag runs whatever failed", (y) => y.replace("    if: ${{ needs.plan.outputs.skip == 'false' }}\n", "    if: ${{ always() }}\n")],
    ["tag does not wait for the plan", (y) => y.replace("    needs: [plan]\n", "    needs: []\n")],
    ["build runs whatever failed", (y) => y.replace("    needs: [plan, tag]\n", "    needs: [plan, tag]\n    if: ${{ !cancelled() }}\n")],
    ["build does not wait for tag", (y) => y.replace("    needs: [plan, tag]\n", "    needs: [plan]\n")],
    ["publish runs after a failure", (y) => y.replace("    needs: [plan, tag, build, sign]\n", "    needs: [plan, tag, build, sign]\n    if: failure()\n")],
    ["the workflow picks a shell", (y) => y.replace("\njobs:\n", "\ndefaults:\n  run:\n    shell: bash {0} || true\n\njobs:\n")],
    ["a job picks a shell", (y) => y.replace("    name: Plan\n", "    name: Plan\n    defaults:\n      run:\n        shell: bash {0} || true\n")],
  ])("refuses a copy where %s", (_name, mutate) => {
    const changed = mutate(nightly);
    expect(changed, "the mutation changed nothing").not.toBe(nightly);
    expect(nightlyRefProblems(changed)).not.toEqual([]);
  });

  it("runs only in the owner's repository, never a fork", () => {
    expect(job(nightly, "plan")).toContain("if: github.repository == 'bharathvbcr/WayLode'");
    expect(job(nightly, "cleanup")).toContain("github.repository == 'bharathvbcr/WayLode'");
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

  it("downloads both Linux headless suite archives by exact name in sign-installers.yml only for non-nightly versions", () => {
    const signJob = job(sign, "sign");
    for (const target of ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]) {
      expect(signJob).toContain(`- name: Download Headless Suite Archive (${target})`);
      expect(signJob).toContain(`name: release-assets-headless-suite-${target}`);
    }
    const matches = [...signJob.matchAll(/if: \$\{\{ !contains\(inputs\.version, '-nightly\.'\) \}\}/g)];
    expect(matches).toHaveLength(2);
  });
});
