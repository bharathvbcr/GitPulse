#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Chooses which of ci.yml's expensive jobs a pull request needs.
 *
 * Every other event runs everything: this can only leave a job out of a pull
 * request, and `main` then runs what was left out. What always runs, and is not
 * decided here, is every check the ruleset on `main` requires.
 *
 * - `rust`: the Linux Rust suite and the musl build.
 * - `ui`: the Chrome sweep.
 * - `full`: the Windows and macOS Rust suites and the WKWebView sweep. On a pull
 *   request only when it changes how those jobs themselves run.
 *
 * It errs towards running. A path is left out only when it is under a root
 * listed below as inert, and a path inert for Rust still counts when some `.rs`
 * file names it, since Rust tests read fixtures, scripts and components from
 * outside their own tree. A path nobody thought of runs everything but `full`.
 *
 * Exits 0 always. A change that cannot be read runs every job, with a warning.
 */

import { spawnSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** @typedef {{ rust: boolean, ui: boolean, full: boolean }} Plan */

/** How the jobs themselves run: a mistake here shows only by running them all. */
const PIPELINE = /^(?:\.github\/workflows\/ci\.yml|scripts\/(?:ci-plan|check-shard-coverage)\.mjs|scripts\/ci-linux-rust-build\.sh|src-tauri\/\.config\/|\.cargo\/|rust-toolchain\.toml$)/;

/** Prose, which neither suite reads unless a `.rs` file names it. */
const PROSE = /^(?:docs|wiki|specs|brand)\/|^[^/]+\.md$|^LICENSE/;

/**
 * Roots the Rust suites read only by naming a file in a `.rs` source. `src`,
 * `scripts`, `.github`, `.githooks` and `distribution` are not among them: tests
 * such as acl_contract.rs and git_config_posture.rs walk those whole trees.
 */
export const RUST_INERT = /^(?:apps|go|public|tests|\.devcontainer)\//;

/** Roots the browser pages do not load, less the files in them that `src/` imports. */
export const UI_INERT = /^(?:src-tauri\/(?!vendored\/|src\/github\/run_outcome_cases\.json)|crates\/(?!waylode-term\/vt\/)|apps\/|go\/|plugins\/|protocols\/|distribution\/|\.github\/|\.githooks\/|\.devcontainer\/|scripts\/(?!browser-regressions|harness-page-runner|app-version|build-evidence|dev-port|fixtures\/|vite-))/;

/**
 * @param {string[]} files  repository-relative paths the pull request changes
 * @param {(file: string) => boolean} namedInRust  whether some `.rs` file names it
 * @param {boolean} draft
 * @returns {Plan}
 */
export function planPullRequest(files, namedInRust, draft) {
  // No file at all is a change that could not be read, not one with nothing to test.
  if (files.length === 0) return { rust: true, ui: true, full: true };
  const full = files.some((file) => PIPELINE.test(file));
  // A draft cannot be merged; the checks and clippy still run on it.
  if (draft) return { rust: false, ui: false, full: false };
  return {
    full,
    rust: full || files.some((file) => !(PROSE.test(file) || RUST_INERT.test(file)) || namedInRust(file)),
    ui: full || files.some((file) => !(PROSE.test(file) || UI_INERT.test(file))),
  };
}

/** @param {string[]} args */
function git(args) {
  const result = spawnSync("git", args, { cwd: REPO_ROOT, encoding: "utf8", timeout: 60_000, maxBuffer: 64 * 1024 * 1024 });
  if (result.error || result.signal) throw new Error(`git ${args[0]} did not finish: ${result.error?.message ?? result.signal}`);
  return { status: result.status, stdout: result.stdout, stderr: result.stderr };
}

/** The paths that differ between the base (first parent) and the merge, both sides of a rename. */
function changedFiles() {
  const { status, stdout, stderr } = git(["diff", "--name-only", "--no-renames", "-z", "HEAD^1", "HEAD"]);
  if (status !== 0) throw new Error(`the change could not be read: ${stderr.trim()}`);
  return stdout.split("\0").filter(Boolean);
}

/**
 * Whether a Rust source of ours names this file. Vendored crates are left out:
 * they read only their own trees, and mention names like `CHANGELOG.md` as data.
 * @param {string} file
 */
export function namedInRustSources(file) {
  const { status, stderr } = git(["grep", "-qF", "-e", path.basename(file), "--", "*.rs", ":(exclude)src-tauri/vendored"]);
  if (status === 0) return true;
  if (status === 1) return false;
  throw new Error(`git grep failed: ${stderr.trim()}`);
}

function main() {
  const pullRequest = process.env.GITHUB_EVENT_NAME === "pull_request";
  const files = pullRequest ? changedFiles() : [];
  const plan = pullRequest
    ? planPullRequest(files, namedInRustSources, process.env.DRAFT === "true")
    : { rust: true, ui: true, full: true };
  const lines = Object.entries(plan).map(([lane, run]) => `${lane}=${run}`);
  console.log(lines.join("\n"));
  if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${lines.join("\n")}\n`);
  if (pullRequest && process.env.GITHUB_STEP_SUMMARY) {
    /** @param {boolean} run */
    const say = (run) => (run ? "runs" : `**not run here**, runs ${process.env.DRAFT === "true" ? "once this is no longer a draft, or on main" : "on main after the merge"}`);
    appendFileSync(
      process.env.GITHUB_STEP_SUMMARY,
      [
        `### CI plan (${files.length} file(s) changed${process.env.DRAFT === "true" ? ", draft" : ""})`,
        `- Checks, unit tests and clippy on Linux, macOS and Windows: runs`,
        `- Linux Rust suite: ${say(plan.rust)}`,
        `- Chrome sweep: ${say(plan.ui)}`,
        `- Windows and macOS Rust suites, WKWebView sweep: ${say(plan.full)}`,
        "",
        "The whole matrix on a branch: `gh workflow run ci.yml --ref <branch>`",
        "",
      ].join("\n"),
    );
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    // Nothing written means every job runs. Failing here would be worse: jobs
    // without an `if` of their own are skipped when any job before them failed.
    const message = error instanceof Error ? error.message : String(error);
    console.log(`::warning title=CI plan::Every job runs: ${message.replaceAll("\n", " ")}`);
  }
}
