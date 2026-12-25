// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { loadStackManifest, renderStackDocsForRoot, runStackDocsCli } from "./gen-docs.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("committed GitPulse docs match vendored stack manifest and preserve DevCouncil replace note", () => {
  const manifest = loadStackManifest(REPO_ROOT);
  const vendored = (/** @type {string} */ file, /** @type {string} */ name) => {
    const text = readFileSync(path.join(REPO_ROOT, "src-tauri/vendored", file), "utf8");
    const value = text.match(new RegExp(`^pub const ${name}: \\w+ = (\\d+);`, "m"));
    assert.ok(value, `${file} no longer declares ${name}`);
    return Number(value[1]);
  };
  assert.equal(manifest.schemas.workbench_schema, vendored("dc-store/src/workbench/mod.rs", "WORKBENCH_SCHEMA"));
  assert.equal(
    manifest.schemas.min_reader_schema_version,
    vendored("devmap-store/src/schema.rs", "MIN_READER_SCHEMA_VERSION"),
  );
  assert.equal(
    manifest.schemas.host_contract_version,
    vendored("devmap-query/src/contract.rs", "HOST_CONTRACT_VERSION"),
  );

  const res = renderStackDocsForRoot({ root: REPO_ROOT, repoName: "GitPulse" });
  assert.deepEqual(res.missingMarkers, []);
  assert.deepEqual(res.claimIssues, []);
  for (const item of res.results) {
    assert.equal(item.changed, false, `${item.relPath} drifted from vendored stack manifest`);
  }

  const build = fs.readFileSync(path.join(REPO_ROOT, "docs/BUILD_FROM_SOURCE.md"), "utf8");
  assert.match(build, /`go install …@latest` fails here because the module has a `replace` line:/);
});

test("GitPulse --check fails when stale schema 17 or unpublished v0.2.0-beta.2 link is reintroduced", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "gitpulse-stack-docs-"));
  try {
    for (const rel of [
      "protocols/release-train/v1.json",
      "protocols/schema-versions/v1.json",
      "README.md",
      "docs/BUILD_FROM_SOURCE.md",
      "docs/INSTALLATION.md",
      "docs/README.md",
      "wiki/Installation.md",
      "contracts/lease.schema.md",
      "docs/RELEASE_NOTES_v0.2.0.md",
      "src-tauri/src/tool_install/release.rs",
    ]) {
      const dst = path.join(tmp, rel);
      fs.mkdirSync(path.dirname(dst), { recursive: true });
      fs.copyFileSync(path.join(REPO_ROOT, rel), dst);
    }
    const relRs = path.join(tmp, "src-tauri/src/tool_install/release.rs");
    fs.writeFileSync(
      relRs,
      fs.readFileSync(relRs, "utf8").replace("requires at least 30", "requires at least 29"),
      "utf8",
    );
    assert.equal(runStackDocsCli(["--check", "--repo", "GitPulse", "--root", tmp]), 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test("GitPulse --check names each download page that links to an unpublished release", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "gitpulse-unpublished-link-"));
  /** @type {string[]} */
  const errors = [];
  const original = console.error;
  try {
    for (const rel of ["protocols", "README.md", "docs", "wiki", "contracts", "src-tauri/src/tool_install/release.rs"]) {
      fs.cpSync(path.join(REPO_ROOT, rel), path.join(tmp, rel), { recursive: true });
    }
    assert.equal(runStackDocsCli(["--check", "--repo", "GitPulse", "--root", tmp]), 0);
    const trainFile = path.join(tmp, "protocols/release-train/v1.json");
    const { published_tag, target_tag } = JSON.parse(fs.readFileSync(trainFile, "utf8")).repositories.GitPulse;
    if (published_tag === target_tag) return; // Nothing is unpublished, so no link can be wrong.
    console.error = (...args) => errors.push(args.join(" "));
    for (const rel of ["docs/README.md", "docs/INSTALLATION.md", "wiki/Installation.md"]) {
      const page = path.join(tmp, rel);
      const before = fs.readFileSync(page, "utf8");
      fs.writeFileSync(page, `${before}\n[Get it](https://github.com/bharathvbcr/GitPulse/releases/tag/${target_tag})\n`);
      errors.length = 0;
      assert.equal(runStackDocsCli(["--check", "--repo", "GitPulse", "--root", tmp]), 1);
      assert.match(errors.join("\n"), new RegExp(`${rel}: links to unpublished release tag`));
      fs.writeFileSync(page, before);
    }
  } finally {
    console.error = original;
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test("the release-train sync commits every page it regenerates", () => {
  const workflow = readFileSync(path.join(REPO_ROOT, ".github/workflows/sync-release-train.yml"), "utf8");
  const staged = workflow.match(/^\s*git add (.+)$/m)?.[1].split(/\s+/) ?? [];
  const { results } = renderStackDocsForRoot({ root: REPO_ROOT, repoName: "GitPulse" });
  for (const { relPath } of results) {
    assert.ok(
      staged.some((entry) => (entry.endsWith("/") ? relPath.startsWith(entry) : relPath === entry)),
      `${relPath} is regenerated by the sync but never staged`,
    );
  }
});
