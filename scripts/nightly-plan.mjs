#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Decide whether tonight's nightly is cut, and what it is called.
 *
 * Runs in nightly.yml's read-only `plan` job on the default branch. A nightly
 * is cut when ALL of these hold; otherwise the run ends green with the reason:
 *
 *   - no PUBLISHED nightly exists for today (a tag is never moved). Only a
 *     nightly tag with a published prerelease counts as a nightly: the tag is
 *     pushed before the build, so a failed run leaves a tag that shipped
 *     nothing, and keying on it would skip every later day green. Today's tag
 *     with no published release is an error (nightly.yml's cleanup job deletes
 *     it; delete it by hand if that failed), never a quiet skip;
 *   - main has moved since the last PUBLISHED nightly: the last nightly tag points at the
 *     detached bump commit, so what is compared with the commit is that
 *     commit's PARENT, the main commit it was cut from (--force skips this);
 *   - ci.yml has a completed successful push run for the commit.
 *
 * The commit is the newest on main that ci.yml finished green, not main's HEAD:
 * CI tests main in batches (docs/CI.md), so on a busy day HEAD's run has not
 * finished, and a plan that looked only there cut nothing for weeks. Commits
 * older than the last nightly's are never considered, nor any from before the
 * newest change to the build workflows: GitHub runs those as they are at HEAD,
 * with the scripts of the commit they build.
 *
 * A nightly whose version would not be ABOVE what nightly.json holds is an
 * error, never a skip: the channel only rises, so such a run would ship a
 * build no install is offered, and every later day would stall green the same
 * way (typically after a stable release was tagged off main without bumping
 * the app version past it).
 *
 * A CI state that could not be read is an error, not a skip: "could not check"
 * must never look like "checked and red".
 *
 * Version: the base is the app version tauri.conf.json carries at that commit,
 * nightlyVersionFor(base, today): X.Y.Z-pre -> X.Y.Z-nightly.D, stable X.Y.Z ->
 * X.Y.(Z+1)-nightly.D.
 *
 * Exit codes: 0 decided (see the outputs) · 1 could not decide · 2 bad arguments.
 */
import { appendFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { compareReleaseVersions, isCalendarDate, nightlyVersionFor, parseNightlyTag, parseReleaseVersion } from "./check-release-version.mjs";
import { listReleases } from "./nightly-release.mjs";
import { ROLLING_TAG, ghApi, listAssets, readAsset, RELEASE_REPO, sleepSync, withRetry } from "./publish-channel-manifests.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

/**
 * @typedef {{ tag: string, parent: string }} NightlyTag a nightly tag and the main commit it was cut from
 * @typedef {"success" | "failure" | "pending" | "missing"} CiState
 */

/** What builds and signs a nightly, which a run takes from HEAD and not from the commit it builds. */
const BUILD_WORKFLOWS = [".github/workflows/nightly.yml", ".github/workflows/build-installers.yml", ".github/workflows/sign-installers.yml"];

/**
 * `tags` are the nightly tags that have a published prerelease; `unpublished`
 * are nightly tags that do not.
 *
 * `channelHead` is the version nightly.json holds, or null when it holds none.
 *
 * @param {{ head: string, today: string, base: string, tags: NightlyTag[], unpublished?: string[], ci: CiState, force?: boolean, channelHead?: string | null }} input
 * @returns {{ skip: boolean, reason: string, date: string, version: string, tag: string, head: string }}
 */
export function planNightly({ head, today, base, tags, unpublished = [], ci, force = false, channelHead = null }) {
  if (!/^[a-f0-9]{40}$/.test(head)) throw new Error("head must be a full commit SHA");
  if (!isCalendarDate(today)) throw new Error(`today ${JSON.stringify(today)} is not a calendar day (YYYYMMDD)`);
  const version = nightlyVersionFor(base, today);
  const tag = `nightly-${today}`;
  /** @param {string} reason */
  const skip = (reason) => ({ skip: true, reason, date: today, version, tag, head });
  for (const entry of tags) {
    if (!parseNightlyTag(entry.tag).ok) throw new Error(`not a nightly tag: ${JSON.stringify(entry.tag)}`);
  }
  for (const name of unpublished) {
    if (!parseNightlyTag(name).ok) throw new Error(`not a nightly tag: ${JSON.stringify(name)}`);
  }
  if (tags.some((entry) => entry.tag === tag)) return skip(`${tag} is already published`);
  if (unpublished.includes(tag)) throw new Error(`${tag} exists without a published release (a failed run); delete its tag and draft to retry today's nightly`);
  const latest = [...tags].sort((a, b) => (a.tag < b.tag ? 1 : -1))[0];
  if (!force && latest && latest.parent === head) return skip(`no newer commit of main is tested since ${latest.tag} (still ${head.slice(0, 12)})`);
  if (ci !== "success") return skip(`ci.yml has no successful push run for ${head.slice(0, 12)} (${ci})`);
  if (channelHead !== null && compareReleaseVersions(version, channelHead) <= 0) {
    throw new Error(`planned ${version} is not above ${channelHead}, which nightly.json already holds: the app version on main (${base}) is behind a release already cut; bump it so nightlies rise again`);
  }
  return { skip: false, reason: latest ? `main moved since ${latest.tag}` : "no earlier nightly", date: today, version, tag, head };
}

/** @param {string} program @param {string[]} args */
function run(program, args) {
  const result = spawnSync(program, args, { encoding: "utf8", timeout: 60_000, maxBuffer: 4 * 1024 * 1024 });
  if (result.error || result.status !== 0) throw new Error(`${program} ${args.join(" ")} failed: ${(result.stderr ?? "").trim().slice(0, 200) || String(result.error)}`);
  return result.stdout.trim();
}

/**
 * The state of ci.yml's newest push run for `head`, read from the API.
 *
 * @param {string} repo
 * @param {string} head
 * @param {import("./publish-channel-manifests.mjs").Gh} [gh]
 * @returns {CiState}
 */
export function ciStateFor(repo, head, gh = ghApi) {
  const res = withRetry(() => gh("GET", `repos/${repo}/actions/workflows/ci.yml/runs?head_sha=${head}&event=push&per_page=1`), { what: "read ci.yml runs" });
  const runs = JSON.parse(res.body).workflow_runs;
  if (!Array.isArray(runs)) throw new Error("ci.yml run list is malformed");
  if (runs.length === 0) return "missing";
  const latest = runs[0];
  if (latest.head_sha !== head || latest.event !== "push") return "missing";
  if (latest.status !== "completed") return "pending";
  return latest.conclusion === "success" ? "success" : "failure";
}

/**
 * The commit a nightly is cut from: the newest of `commits` (main, newest first)
 * that has a successful push run, or HEAD and its state when none has. The search
 * ends at `last`, the commit the last nightly was cut from.
 *
 * @param {string} repo
 * @param {string[]} commits
 * @param {string | null} last
 * @param {import("./publish-channel-manifests.mjs").Gh} [gh]
 * @returns {{ head: string, ci: CiState }}
 */
export function newestTested(repo, commits, last, gh = ghApi) {
  const res = withRetry(() => gh("GET", `repos/${repo}/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&per_page=100`), { what: "read ci.yml's green runs" });
  const runs = JSON.parse(res.body).workflow_runs;
  if (!Array.isArray(runs)) throw new Error("ci.yml run list is malformed");
  const green = new Set(runs.filter((run) => run.event === "push" && run.head_branch === "main" && run.conclusion === "success").map((run) => run.head_sha));
  const end = last === null ? -1 : commits.indexOf(last);
  const found = (end < 0 ? commits : commits.slice(0, end + 1)).find((sha) => green.has(sha));
  return found ? { head: found, ci: "success" } : { head: commits[0], ci: ciStateFor(repo, commits[0], gh) };
}

/**
 * The version nightly.json holds on the rolling release, or null when the
 * release or the file does not exist. An unreadable file is an error.
 *
 * @param {string} repo
 * @param {import("./publish-channel-manifests.mjs").Gh} [gh]
 * @param {(ms: number) => void} [sleep]
 * @returns {string | null}
 */
export function nightlyChannelVersion(repo, gh = ghApi, sleep = sleepSync) {
  const res = withRetry(() => gh("GET", `repos/${repo}/releases/tags/${ROLLING_TAG}`), { what: `read release ${ROLLING_TAG}`, ok: [200, 404], sleep });
  if (res.status === 404) return null;
  const asset = listAssets(gh, repo, JSON.parse(res.body).id, sleep).find((candidate) => candidate.name === "nightly.json");
  if (!asset) return null;
  const version = JSON.parse(readAsset(gh, repo, asset, sleep)).version;
  if (typeof version !== "string" || parseReleaseVersion(version) === null) throw new Error("nightly.json does not carry a release version");
  return version;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ force: boolean, date?: string, repo: string }} */
  const options = { force: false, repo: process.env.GH_REPO ?? RELEASE_REPO };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--force") options.force = true;
    else if (arg === "--date" || arg === "--repo") {
      const value = argv[++i];
      if (!value) throw new Error(`${arg} requires a value`);
      options[arg === "--date" ? "date" : "repo"] = value;
    } else throw new Error(`unknown argument: ${arg}`);
  }
  return options;
}

export function usage() {
  return formatUsage({
    name: "nightly-plan",
    summary: "Decide whether tonight's nightly is cut (main moved, CI green, no tag today) and print its date, version and tag.",
    flags: [
      { flag: "--force", description: "cut even when main has not moved since the last nightly" },
      { flag: "--date <YYYYMMDD>", description: "the day to name (default: today, UTC)" },
      { flag: "--repo <owner/name>", description: "repository for the CI lookup (default GH_REPO)" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 decided; writes skip, reason, date, version, tag and head to GITHUB_OUTPUT when set · 1 could not decide · 2 bad arguments",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let options;
  try {
    options = parseArgs(argv);
  } catch (err) {
    console.error(`nightly-plan: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  try {
    const today = options.date ?? new Date().toISOString().slice(0, 10).replaceAll("-", "");
    const names = run("git", ["tag", "--list", "nightly-*"]).split("\n").filter(Boolean);
    const published = new Set(listReleases(ghApi, options.repo, sleepSync).filter((release) => release.draft === false && release.prerelease === true).map((release) => release.tag_name));
    const tags = names.filter((tag) => published.has(tag)).map((tag) => ({ tag, parent: run("git", ["rev-parse", `${tag}^{commit}^`]) }));
    const unpublished = names.filter((tag) => !published.has(tag));
    const last = [...tags].sort((a, b) => (a.tag < b.tag ? 1 : -1))[0]?.parent ?? null;
    const commits = run("git", ["rev-list", "--first-parent", "-n", "200", "HEAD"]).split("\n");
    const builders = run("git", ["log", "-1", "--first-parent", "--format=%H", "HEAD", "--", ...BUILD_WORKFLOWS]);
    const { head, ci } = newestTested(options.repo, commits.slice(0, commits.indexOf(builders) + 1 || undefined), last);
    const conf = JSON.parse(run("git", ["show", `${head}:src-tauri/tauri.conf.json`]));
    const decision = planNightly({ head, today, base: String(conf.version), tags, unpublished, ci, force: options.force, channelHead: nightlyChannelVersion(options.repo) });
    console.log(JSON.stringify(decision, null, 2));
    if (process.env.GITHUB_OUTPUT) {
      appendFileSync(process.env.GITHUB_OUTPUT, Object.entries(decision).map(([key, value]) => `${key}=${String(value)}\n`).join(""));
    }
    return 0;
  } catch (err) {
    console.error(`nightly-plan: could not decide: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
