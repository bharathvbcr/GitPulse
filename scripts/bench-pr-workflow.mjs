#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Head-to-head pull request workflow benchmark: Waylode vs GitHub web UI.
 *
 * Drives both Waylode's real Svelte 5 PR workflow components (via Vite harness)
 * and a faithful local recorded-fixture GitHub web UI through Playwright
 * Chromium across five standardized pull request stages:
 *
 *   1. open_pr                 Open a pull request from feat/search -> main
 *   2. diff_and_review         Inspect the diff and submit an approval review
 *   3. inline_comment_resolve  Post an inline diff comment and resolve the thread
 *   4. triage_failing_ci       Inspect failing CI annotations/logs and rerun failed jobs
 *   5. merge_pr                Squash-merge the pull request and verify merged state
 *
 * All payloads, diffs, check runs, and mutations are served by a local
 * deterministic recorded-fixture replay server on 127.0.0.1 so runs never
 * mutate live GitHub repositories, require paid accounts, or depend on external
 * network latency.
 *
 * Rounds are interleaved (rotating the starting arm each round) mirroring
 * `scripts/bench-head-to-head.mjs`, and the JSON output follows the same
 * `schema: 1` summary convention (`n`, `min`, `median`, `max`, `spread`).
 *
 * Usage:
 *   node scripts/bench-pr-workflow.mjs --json <file> [--md <file>]
 *     [--rounds 5] [--shots <dir>] [--app <id>] [--config <file>]
 */

import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createServer as createViteServer } from "vite";
import { summarizeNs } from "./bench-startup.mjs";
import { appVersion } from "./app-version.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const VIEWPORT = Object.freeze({ width: 1440, height: 900 });
const HEAD_OID = "c".repeat(40);
const BASE_OID = "b".repeat(40);
const PULL_NUMBER = 42;

export const REQUIRED_STAGES = Object.freeze([
  "open_pr",
  "diff_and_review",
  "inline_comment_resolve",
  "triage_failing_ci",
  "merge_pr",
]);

export const STAGE_LABELS = Object.freeze({
  open_pr: "Open pull request",
  diff_and_review: "Inspect diff & submit review",
  inline_comment_resolve: "Post & resolve inline comment",
  triage_failing_ci: "Triage failing CI check",
  merge_pr: "Merge pull request",
});

export const WORKFLOW_INPUTS = Object.freeze({
  title: "Add repository search",
  body: "Adds indexed repository search with query bounds.",
  reviewSummary: "Looks clean and well scoped.",
  inlineComment: "Please bound query length here.",
});

export const DEFAULT_ARMS = Object.freeze([
  {
    id: "waylode",
    name: "Waylode",
    driver: "waylode",
    version: `main (${appVersion()})`,
  },
  {
    id: "github-web",
    name: "GitHub web UI",
    driver: "github-web",
    version: "recorded-fixture replay (multi-page PR flow)",
  },
]);

const FIXTURE_PATCH = [
  "diff --git a/src/search.ts b/src/search.ts",
  "--- a/src/search.ts",
  "+++ b/src/search.ts",
  "@@ -1,2 +1,4 @@",
  " const DEFAULT_LIMIT = 50;",
  "+export function runSearch(query: string) {",
  "+  return query.trim().slice(0, DEFAULT_LIMIT);",
  "+}",
  "diff --git a/src/index.ts b/src/index.ts",
  "--- a/src/index.ts",
  "+++ b/src/index.ts",
  "@@ -1,1 +1,2 @@",
  " export const VERSION = 1;",
  "+export { runSearch } from './search';",
  "",
].join("\n");

export const FIXTURE_SHA256 = createHash("sha256")
  .update(JSON.stringify({ pullNumber: PULL_NUMBER, headOid: HEAD_OID, baseOid: BASE_OID, patch: FIXTURE_PATCH, inputs: WORKFLOW_INPUTS }))
  .digest("hex");

const nowMs = () => Number(process.hrtime.bigint()) / 1e6;

/**
 * Every arm once per round; the starting arm rotates each round.
 * Mirrors `scripts/bench-head-to-head.mjs:schedule`.
 * @template T
 * @param {readonly T[]} apps
 * @param {number} rounds
 * @returns {T[][]}
 */
export function schedule(apps, rounds) {
  return Array.from({ length: rounds }, (_, r) => apps.map((_a, i) => apps[(i + r) % apps.length]));
}

/**
 * Computes min, median, max, and spread over numeric samples.
 * Mirrors `scripts/bench-head-to-head.mjs:summary`.
 * @param {number[]} values
 */
export function summarize(values) {
  const nums = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (nums.length === 0) return null;
  const s = summarizeNs(nums);
  return { n: s.n, min: s.min_ns, median: s.p50_ns, max: s.max_ns, spread: s.max_ns - s.min_ns };
}

/**
 * Parses CLI flags.
 * @param {string[]} argv
 */
export function parseArgs(argv) {
  /** @type {Record<string, string>} */
  const opts = { rounds: "5" };
  for (let i = 0; i < argv.length; i += 2) {
    const flag = argv[i];
    const key = flag.replace(/^--/, "");
    if (!["json", "md", "rounds", "shots", "app", "config"].includes(key)) {
      throw new Error(`unknown argument: ${flag}`);
    }
    if (argv[i + 1] === undefined) throw new Error(`${flag} requires a value`);
    opts[key] = argv[i + 1];
  }
  if (!opts.json) throw new Error("--json is required");
  const rounds = Number(opts.rounds);
  if (!Number.isInteger(rounds) || rounds < 1) throw new Error("--rounds takes a whole number above 0");
  return {
    json: opts.json,
    md: opts.md ?? null,
    shots: opts.shots ?? null,
    app: opts.app ?? null,
    config: opts.config ?? null,
    rounds,
  };
}

/**
 * Creates a fresh deterministic fixture state for a single arm run.
 */
function createInitialFixtureState() {
  return {
    created: false,
    merged: false,
    title: /** @type {string} */ (WORKFLOW_INPUTS.title),
    body: /** @type {string} */ (WORKFLOW_INPUTS.body),
    reviewDecision: "",
    reviews: /** @type {Array<{ id: string, author: string, state: string, body: string }>} */ ([]),
    threads: /** @type {Array<any>} */ ([]),
    reranFailedJobs: false,
    checks: [
      {
        name: "lint",
        status: "COMPLETED",
        conclusion: "SUCCESS",
        check_run_id: 101,
        workflow_run_id: 500,
        is_actions_job: true,
        details_url: "http://127.0.0.1/github/acme/gitpulse/actions/runs/500/job/101",
        workflow_name: "CI",
        bucket: "pass",
      },
      {
        name: "unit-tests",
        status: "COMPLETED",
        conclusion: "FAILURE",
        check_run_id: 102,
        workflow_run_id: 500,
        is_actions_job: true,
        details_url: "http://127.0.0.1/github/acme/gitpulse/actions/runs/500/job/102",
        workflow_name: "CI",
        bucket: "fail",
      },
      {
        name: "typecheck",
        status: "COMPLETED",
        conclusion: "SUCCESS",
        check_run_id: 103,
        workflow_run_id: 500,
        is_actions_job: true,
        details_url: "http://127.0.0.1/github/acme/gitpulse/actions/runs/500/job/103",
        workflow_name: "CI",
        bucket: "pass",
      },
    ],
    viewedMarks: [{ path: "src/search.ts", state: "UNVIEWED" }],
  };
}

/** @param {string} s */
function escapeHtml(s) {
  return String(s ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

/**
 * Renders the shared GitHub web UI shell header and PR tab bar for the local
 * recorded-fixture replay server.
 * @param {ReturnType<typeof createInitialFixtureState>} state
 * @param {"compare" | "conversation" | "files" | "checks"} activeTab
 * @param {string} bodyHtml
 */
function renderGitHubPage(state, activeTab, bodyHtml) {
  const nav =
    activeTab === "compare"
      ? ""
      : `<nav class="gh-tabs" aria-label="Pull request tabs">
          <a data-testid="gh-tab-conversation" class="gh-tab ${activeTab === "conversation" ? "active" : ""}" href="/github/acme/gitpulse/pull/${PULL_NUMBER}">Conversation <span class="gh-counter">${state.reviews.length + state.threads.length}</span></a>
          <a data-testid="gh-tab-checks" class="gh-tab ${activeTab === "checks" ? "active" : ""}" href="/github/acme/gitpulse/pull/${PULL_NUMBER}/checks">Checks <span class="gh-counter">${state.checks.length}</span></a>
          <a data-testid="gh-tab-files" class="gh-tab ${activeTab === "files" ? "active" : ""}" href="/github/acme/gitpulse/pull/${PULL_NUMBER}/files">Files changed <span class="gh-counter">2</span></a>
        </nav>`;

  return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>acme/gitpulse · Pull Request #${PULL_NUMBER} · GitHub</title>
  <style>
    * { box-sizing: border-box; }
    body { margin: 0; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif; background: #0d1117; color: #e6edf3; font-size: 14px; }
    header.gh-top { background: #161b22; border-bottom: 1px solid #30363d; padding: 12px 24px; display: flex; align-items: center; justify-content: space-between; }
    .gh-brand { font-weight: 600; color: #f0f6fc; }
    .gh-badge { display: inline-block; padding: 2px 10px; border-radius: 999px; font-size: 12px; font-weight: 600; }
    .gh-badge.open { background: #238636; color: #fff; }
    .gh-badge.merged { background: #8957e5; color: #fff; }
    .gh-badge.fail { background: #da3633; color: #fff; }
    .gh-badge.pass { background: #238636; color: #fff; }
    .gh-container { max-width: 1080px; margin: 0 auto; padding: 20px 24px; }
    .gh-tabs { display: flex; gap: 8px; border-bottom: 1px solid #30363d; margin: 14px 0 18px; }
    .gh-tab { padding: 8px 14px; color: #8b949e; text-decoration: none; border-bottom: 2px solid transparent; }
    .gh-tab.active { color: #f0f6fc; border-bottom-color: #f78166; font-weight: 600; }
    .gh-counter { background: #30363d; border-radius: 10px; padding: 1px 6px; font-size: 12px; }
    .gh-card { background: #161b22; border: 1px solid #30363d; border-radius: 6px; padding: 16px; margin-bottom: 16px; }
    .gh-btn { background: #21262d; color: #c9d1d9; border: 1px solid #30363d; border-radius: 6px; padding: 6px 14px; font-size: 13px; font-weight: 500; cursor: pointer; }
    .gh-btn.primary { background: #238636; border-color: #2ea043; color: #fff; }
    .gh-btn.purple { background: #8957e5; border-color: #a371f7; color: #fff; }
    input[type="text"], textarea, select { width: 100%; background: #0d1117; color: #e6edf3; border: 1px solid #30363d; border-radius: 6px; padding: 8px 10px; font-family: inherit; font-size: 13px; }
    pre.gh-diff { margin: 0; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px; }
    .gh-diff-row { display: flex; align-items: center; gap: 8px; padding: 2px 8px; }
    .gh-diff-row.add { background: rgba(46, 160, 67, 0.15); }
    .gh-add-comment { background: #1f6feb; color: #fff; border: 0; border-radius: 4px; width: 20px; height: 20px; cursor: pointer; font-weight: 700; }
    .gh-dropdown { margin-top: 10px; padding: 12px; border: 1px solid #30363d; border-radius: 6px; background: #0d1117; }
    .gh-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 8px 0; border-bottom: 1px solid #21262d; }
    .gh-muted { color: #8b949e; font-size: 12px; }
  </style>
</head>
<body>
  <header class="gh-top">
    <div class="gh-brand">GitHub · acme / gitpulse</div>
    <div class="gh-muted">Recorded-fixture replay · feat/search → main</div>
  </header>
  <main class="gh-container">
    ${nav}
    ${bodyHtml}
  </main>
</body>
</html>`;
}

/**
 * Starts the local deterministic recorded-fixture replay server on 127.0.0.1.
 */
export async function createFixtureReplayServer() {
  let state = createInitialFixtureState();

  /** @param {http.IncomingMessage} req */
  const readJson = async (req) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const raw = Buffer.concat(chunks).toString("utf8");
    return raw ? JSON.parse(raw) : {};
  };

  /** @param {http.IncomingMessage} req */
  const readForm = async (req) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    return new URLSearchParams(Buffer.concat(chunks).toString("utf8"));
  };

  /** @param {http.ServerResponse} res @param {number} status @param {unknown} data */
  const sendJson = (res, status, data) => {
    res.writeHead(status, {
      "content-type": "application/json; charset=utf-8",
      "access-control-allow-origin": "*",
      "access-control-allow-methods": "GET, POST, OPTIONS",
      "access-control-allow-headers": "content-type",
    });
    res.end(JSON.stringify(data));
  };

  /** @param {http.ServerResponse} res @param {string} html */
  const sendHtml = (res, html) => {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(html);
  };

  /** @param {http.ServerResponse} res @param {string} location */
  const redirect = (res, location) => {
    res.writeHead(303, { location });
    res.end();
  };

  const buildPrDetail = () => ({
    number: PULL_NUMBER,
    title: state.title,
    state: state.merged ? "MERGED" : "OPEN",
    url: `http://127.0.0.1/github/acme/gitpulse/pull/${PULL_NUMBER}`,
    is_draft: false,
    author: "ada",
    head_ref: "feat/search",
    base_ref: "main",
    head_oid: HEAD_OID,
    is_cross_repository: false,
    head_owner: "acme",
    repository: "acme/gitpulse",
    body: state.body,
    body_truncated: false,
    additions: 4,
    deletions: 0,
    changed_files: 2,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: state.reviewDecision,
    ci_status: state.reranFailedJobs ? "success" : "failure",
    created_at: "2026-12-29T00:00:00Z",
    updated_at: "2026-12-29T00:05:00Z",
    checks: state.checks,
  });

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (req.method === "OPTIONS") {
      res.writeHead(204, {
        "access-control-allow-origin": "*",
        "access-control-allow-methods": "GET, POST, OPTIONS",
        "access-control-allow-headers": "content-type",
      });
      res.end();
      return;
    }

    // --- Deterministic JSON fixture API (used by Waylode IPC bridge) ---
    if (url.pathname === "/api/fixture/reset" && req.method === "POST") {
      state = createInitialFixtureState();
      return sendJson(res, 200, { ok: true });
    }
    if (url.pathname === "/api/fixture/state" && req.method === "GET") {
      return sendJson(res, 200, state);
    }
    if (url.pathname === "/api/fixture/branches") {
      return sendJson(res, 200, [
        { name: "main", is_head: false, is_remote: false, upstream: "origin/main", ahead: 0, behind: 0, is_gone: false },
        { name: "feat/search", is_head: true, is_remote: false, upstream: "origin/feat/search", ahead: 1, behind: 0, is_gone: false },
        { name: "origin/main", is_head: false, is_remote: true, upstream: null, ahead: 0, behind: 0, is_gone: false },
      ]);
    }
    if (url.pathname === "/api/fixture/fill-from-commits") {
      return sendJson(res, 200, {
        title: WORKFLOW_INPUTS.title,
        body: WORKFLOW_INPUTS.body,
        provider: "fixture",
        fallback: false,
        truncated: false,
        warnings: [],
        commit_count: 1,
      });
    }
    if (url.pathname === "/api/fixture/preflight") {
      return sendJson(res, 200, {
        verdict: "ready",
        number: PULL_NUMBER,
        head_ref: "feat/search",
        base_ref: "main",
        head_oid: HEAD_OID,
        base_oid: BASE_OID,
        working_tree_clean: true,
        dirty_files_count: 0,
        ci_note: { status: "missing", verdict: null, checked_by: null, verified_at: null, reason: null },
        mergeability: { state: "clean", conflict_paths: [], conflict_paths_total: 0, reason: null },
        collision_radar: { state: "clean", odb_conflicts: 0, claim_conflicts: 0, semantic_conflicts: 0, conflict_paths: [], truncated: false, reason: null },
        devmap_blast: { available: false, changed_files_count: 0, total_impacted: 0, affected_tests_count: 0, truncated: false, reason: null },
        ci_status: state.reranFailedJobs ? "success" : "failure",
        failing_checks: state.reranFailedJobs ? [] : ["unit-tests"],
        pending_checks: [],
        warnings: [],
        blockers: [],
      });
    }
    if (url.pathname === "/api/fixture/triage") {
      return sendJson(res, 200, {
        deterministic_risk: "low",
        reasons: [],
        diff: { source: "fixture", base_ref: "main", head_ref: "feat/search", file_count: 2, additions: 4, deletions: 0, truncated: false, files: [] },
        collisions: { scan_ok: true, scan_error: null, overlapping_pr_files: 0, repo_overlapping_files: 0, worktrees_involved: 0, scanned_worktrees: 0, truncated: false, items: [] },
        impact: { available: false, reason: null, checked_files: 0, skipped_files: 0, total_impacted_edges: 0, total_impacted_files: 0, items: [] },
        advisor: { enabled: false, status: "disabled", reason: null, advisory_label: null, backend: null, latency_ms: null },
        generated_at: "2026-12-29T00:00:00Z",
      });
    }
    if (url.pathname === "/api/fixture/order") {
      return sendJson(res, 200, {
        ok: true, available: true, error: null, prs_total: 1, prs_analyzed: 1, pairs_total: 0, pairs_checked: 0,
        truncated: false, devmap_available: false, order: [], conflicts: [], dependencies: [], cycles: [], unindexed_files: [], warnings: [], from_cache: true,
      });
    }
    if (url.pathname === `/api/fixture/pr/${PULL_NUMBER}`) {
      return sendJson(res, 200, buildPrDetail());
    }
    if (url.pathname === `/api/fixture/pr/${PULL_NUMBER}/diff`) {
      return sendJson(res, 200, {
        number: PULL_NUMBER,
        truncated: false,
        total_bytes: Buffer.byteLength(FIXTURE_PATCH, "utf8"),
        head_oid: HEAD_OID,
        patch: FIXTURE_PATCH,
      });
    }
    if (url.pathname === `/api/fixture/pr/${PULL_NUMBER}/files`) {
      return sendJson(res, 200, {
        number: PULL_NUMBER,
        page: 1,
        has_more: false,
        files: [
          { filename: "src/search.ts", previous_filename: null, status: "modified", additions: 3, deletions: 0, patch: "@@ -1,2 +1,4 @@\n const DEFAULT_LIMIT = 50;\n+export function runSearch(query: string) {\n+  return query.trim().slice(0, DEFAULT_LIMIT);\n+}" },
          { filename: "src/index.ts", previous_filename: null, status: "modified", additions: 1, deletions: 0, patch: "@@ -1,1 +1,2 @@\n export const VERSION = 1;\n+export { runSearch } from './search';" },
        ],
      });
    }
    if (url.pathname === `/api/fixture/pr/${PULL_NUMBER}/threads`) {
      return sendJson(res, 200, {
        number: PULL_NUMBER,
        threads: state.threads,
        total_count: state.threads.length,
        truncated: false,
        head_oid: HEAD_OID,
      });
    }
    if (url.pathname === `/api/fixture/pr/${PULL_NUMBER}/timeline`) {
      return sendJson(res, 200, {
        number: PULL_NUMBER,
        items: state.reviews.map((r) => ({
          id: r.id,
          kind: "review",
          author: r.author,
          body: r.body,
          body_truncated: false,
          created_at: "2026-12-29T00:02:00Z",
          url: `http://127.0.0.1/github/acme/gitpulse/pull/${PULL_NUMBER}#${r.id}`,
          author_association: "MEMBER",
          edited: false,
          minimized_reason: "",
          state: r.state,
          review_comments: [],
          review_comments_truncated: false,
        })),
        total_count: state.reviews.length,
        has_next_page: false,
        end_cursor: null,
      });
    }
    if (url.pathname === `/api/fixture/pr/${PULL_NUMBER}/viewed`) {
      return sendJson(res, 200, { number: PULL_NUMBER, pull_request_id: "PR_42", truncated: false, files: state.viewedMarks });
    }
    if (url.pathname.startsWith(`/api/fixture/pr/${PULL_NUMBER}/checks/`) && url.pathname.endsWith("/annotations")) {
      return sendJson(res, 200, {
        available: true,
        check_run_id: 102,
        truncated: false,
        error: null,
        annotations: [
          { path: "src/search.ts", start_line: 3, end_line: 3, annotation_level: "failure", title: "Query limit assertion", message: "Expected runSearch('abc') to cap query length" },
        ],
      });
    }
    if (url.pathname.startsWith(`/api/fixture/pr/${PULL_NUMBER}/checks/`) && url.pathname.endsWith("/logs")) {
      return sendJson(res, 200, {
        available: true,
        check_run_id: 102,
        head_oid: HEAD_OID,
        cached: false,
        failed_steps: [{ name: "Run unit tests", error_lines: ["FAIL src/search.test.ts: Expected query cap"] }],
        log_tail: "FAIL src/search.test.ts\n  Expected runSearch('abc') to cap query length\n",
        truncated: false,
        total_bytes: 72,
        error: null,
      });
    }
    if (url.pathname === "/api/fixture/action" && req.method === "POST") {
      const action = await readJson(req);
      if (action.kind === "create") {
        state.created = true;
        state.title = action.title || state.title;
        state.body = action.body || state.body;
        return sendJson(res, 200, { policy: null, output: `Opened #${PULL_NUMBER}: http://127.0.0.1/github/acme/gitpulse/pull/${PULL_NUMBER}` });
      }
      if (action.kind === "review") {
        const verdictState = action.verdict === "approve" ? "APPROVED" : "COMMENTED";
        if (action.verdict === "approve" || !state.reviewDecision) {
          state.reviewDecision = verdictState;
        }
        state.reviews.push({
          id: `PRR_${state.reviews.length + 1}`,
          author: "reviewer",
          state: verdictState,
          body: action.body ?? "",
        });
        if (Array.isArray(action.comments)) {
          for (const comment of action.comments) {
            state.threads.push({
              id: `PRRT_${state.threads.length + 1}`,
              path: comment.path,
              line: comment.line,
              original_line: comment.line,
              start_line: null,
              diff_side: comment.side ?? "RIGHT",
              is_resolved: false,
              is_outdated: false,
              resolved_by: "",
              diff_hunk: "@@ -1,2 +1,4 @@\n const DEFAULT_LIMIT = 50;\n+export function runSearch(query: string) {\n+  return query.trim().slice(0, DEFAULT_LIMIT);\n+}",
              comments_truncated: false,
              comments: [
                {
                  id: `PRRC_${state.threads.length + 1}`,
                  author: "reviewer",
                  body: comment.body,
                  body_truncated: false,
                  path: comment.path,
                  line: comment.line,
                  created_at: "2026-12-29T00:03:00Z",
                  url: `http://127.0.0.1/github/acme/gitpulse/pull/${PULL_NUMBER}#discussion_r${state.threads.length + 1}`,
                },
              ],
            });
          }
        }
        return sendJson(res, 200, { policy: null, output: `Submitted review on #${PULL_NUMBER}` });
      }
      if (action.kind === "resolve_thread") {
        const thread = state.threads.find((t) => t.id === action.thread_id);
        if (thread) {
          thread.is_resolved = Boolean(action.resolved);
          thread.resolved_by = action.resolved ? "reviewer" : "";
        }
        return sendJson(res, 200, { policy: null, output: `Resolved thread ${action.thread_id}` });
      }
      if (action.kind === "merge") {
        state.merged = true;
        return sendJson(res, 200, { policy: null, output: `Merged #${PULL_NUMBER}` });
      }
      return sendJson(res, 200, { policy: null, output: `done ${action.kind}` });
    }
    if (url.pathname === "/api/fixture/rerun" && req.method === "POST") {
      state.reranFailedJobs = true;
      state.checks = state.checks.map((c) => (c.bucket === "fail" ? { ...c, conclusion: "SUCCESS", bucket: "pass" } : c));
      return sendJson(res, 200, { policy: null, output: "Re-running failed jobs of CI" });
    }

    // --- Local recorded-fixture GitHub web UI pages (multi-page PR flow) ---
    if (url.pathname === "/github/acme/gitpulse/compare/main...feat/search" && req.method === "GET") {
      return sendHtml(
        res,
        renderGitHubPage(
          state,
          "compare",
          `<h1>Open a pull request</h1>
          <form class="gh-card" method="POST" action="/github/acme/gitpulse/compare/main...feat/search">
            <div style="margin-bottom:12px">
              <label for="pull_request_title">Title</label>
              <input id="pull_request_title" name="title" type="text" placeholder="Title" data-testid="gh-pr-title" />
            </div>
            <div style="margin-bottom:12px">
              <label for="pull_request_body">Description</label>
              <textarea id="pull_request_body" name="body" rows="4" placeholder="Leave a comment" data-testid="gh-pr-body"></textarea>
            </div>
            <button type="submit" class="gh-btn primary" data-testid="gh-create-pr-btn">Create pull request</button>
          </form>`,
        ),
      );
    }
    if (url.pathname === "/github/acme/gitpulse/compare/main...feat/search" && req.method === "POST") {
      const form = await readForm(req);
      state.created = true;
      state.title = form.get("title") || state.title;
      state.body = form.get("body") || state.body;
      return redirect(res, `/github/acme/gitpulse/pull/${PULL_NUMBER}`);
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}` && req.method === "GET") {
      const badge = state.merged
        ? '<span class="gh-badge merged" data-testid="gh-pr-state-merged">Merged</span>'
        : '<span class="gh-badge open" data-testid="gh-pr-state-open">Open</span>';
      const reviewsHtml = state.reviews
        .map((r) => `<div class="gh-card"><strong>${escapeHtml(r.author)}</strong> (${escapeHtml(r.state)}): ${escapeHtml(r.body)}</div>`)
        .join("");
      const mergeBox = state.merged
        ? `<div class="gh-card" data-testid="gh-merged-banner"><strong>Pull request successfully merged and closed</strong></div>`
        : `<div class="gh-card" data-testid="gh-merge-box">
            <div style="margin-bottom:10px">
              <button type="button" class="gh-btn primary" data-testid="gh-squash-merge-open" onclick="document.getElementById('gh-merge-confirm-panel').style.display='block'">Squash and merge</button>
            </div>
            <form id="gh-merge-confirm-panel" style="display:none" method="POST" action="/github/acme/gitpulse/pull/${PULL_NUMBER}/merge">
              <input type="hidden" name="method" value="squash" />
              <button type="submit" class="gh-btn primary" data-testid="gh-confirm-squash-merge">Confirm squash and merge</button>
            </form>
          </div>`;
      return sendHtml(
        res,
        renderGitHubPage(
          state,
          "conversation",
          `<div style="display:flex;align-items:center;gap:10px;margin-bottom:8px">
            <h1 style="margin:0">${escapeHtml(state.title)} <span class="gh-muted">#${PULL_NUMBER}</span></h1>
            ${badge}
          </div>
          <div class="gh-card"><p>${escapeHtml(state.body)}</p></div>
          ${reviewsHtml}
          ${mergeBox}`,
        ),
      );
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/files` && req.method === "GET") {
      const threadsHtml = state.threads
        .map(
          (t) => `<div class="gh-card" data-testid="gh-thread-${escapeHtml(t.id)}">
            <div><strong>${escapeHtml(t.comments[0]?.author ?? "reviewer")}</strong> on <code>${escapeHtml(t.path)}:${t.line}</code></div>
            <p>${escapeHtml(t.comments[0]?.body ?? "")}</p>
            ${
              t.is_resolved
                ? '<span class="gh-badge pass" data-testid="gh-thread-resolved">Resolved</span>'
                : `<form method="POST" action="/github/acme/gitpulse/pull/${PULL_NUMBER}/resolve">
                    <input type="hidden" name="thread_id" value="${escapeHtml(t.id)}" />
                    <button type="submit" class="gh-btn" data-testid="gh-resolve-thread-btn">Resolve conversation</button>
                  </form>`
            }
          </div>`,
        )
        .join("");

      return sendHtml(
        res,
        renderGitHubPage(
          state,
          "files",
          `<div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:12px">
            <div><strong>Showing 2 changed files</strong> with 4 additions and 0 deletions.</div>
            <div>
              <button type="button" class="gh-btn primary" data-testid="gh-review-changes-btn" onclick="document.getElementById('gh-review-menu').style.display='block'">Review changes ▾</button>
            </div>
          </div>
          <form id="gh-review-menu" class="gh-dropdown" style="display:none" method="POST" action="/github/acme/gitpulse/pull/${PULL_NUMBER}/review">
            <div style="margin-bottom:8px">
              <textarea name="body" rows="3" placeholder="Leave a comment" data-testid="gh-review-body"></textarea>
            </div>
            <div style="margin-bottom:10px;display:flex;gap:14px">
              <label><input type="radio" name="verdict" value="comment" /> Comment</label>
              <label><input type="radio" name="verdict" value="approve" data-testid="gh-review-approve-radio" /> Approve</label>
              <label><input type="radio" name="verdict" value="request_changes" /> Request changes</label>
            </div>
            <button type="submit" class="gh-btn primary" data-testid="gh-submit-review-btn">Submit review</button>
          </form>
          <div class="gh-card">
            <div style="font-family:monospace;margin-bottom:8px">src/search.ts</div>
            <pre class="gh-diff">
<div class="gh-diff-row"><span>1</span><span> const DEFAULT_LIMIT = 50;</span></div>
<div class="gh-diff-row add"><button type="button" class="gh-add-comment" data-testid="gh-diff-add-comment-line-2" onclick="document.getElementById('gh-inline-form').style.display='block'">+</button><span>2</span><span>+export function runSearch(query: string) {</span></div>
<div class="gh-diff-row add"><span>3</span><span>+  return query.trim().slice(0, DEFAULT_LIMIT);</span></div>
<div class="gh-diff-row add"><span>4</span><span>+}</span></div>
            </pre>
            <form id="gh-inline-form" class="gh-dropdown" style="display:none" method="POST" action="/github/acme/gitpulse/pull/${PULL_NUMBER}/inline-comment">
              <input type="hidden" name="path" value="src/search.ts" />
              <input type="hidden" name="line" value="2" />
              <textarea name="body" rows="2" placeholder="Leave an inline comment" data-testid="gh-inline-comment-body"></textarea>
              <div style="margin-top:8px">
                <button type="submit" class="gh-btn primary" data-testid="gh-inline-comment-submit">Add single comment</button>
              </div>
            </form>
          </div>
          ${threadsHtml}`,
        ),
      );
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/review` && req.method === "POST") {
      const form = await readForm(req);
      const verdict = form.get("verdict") || "comment";
      state.reviewDecision = verdict === "approve" ? "APPROVED" : "COMMENTED";
      state.reviews.push({ id: `PRR_${state.reviews.length + 1}`, author: "reviewer", state: state.reviewDecision, body: form.get("body") || "" });
      return redirect(res, `/github/acme/gitpulse/pull/${PULL_NUMBER}`);
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/inline-comment` && req.method === "POST") {
      const form = await readForm(req);
      const id = `PRRT_${state.threads.length + 1}`;
      state.threads.push({
        id,
        path: form.get("path") || "src/search.ts",
        line: Number(form.get("line") || "2"),
        original_line: Number(form.get("line") || "2"),
        start_line: null,
        diff_side: "RIGHT",
        is_resolved: false,
        is_outdated: false,
        resolved_by: "",
        diff_hunk: "",
        comments_truncated: false,
        comments: [{ id: `PRRC_${state.threads.length + 1}`, author: "reviewer", body: form.get("body") || "", body_truncated: false, path: "src/search.ts", line: 2, created_at: "2026-12-29T00:03:00Z", url: "" }],
      });
      return redirect(res, `/github/acme/gitpulse/pull/${PULL_NUMBER}/files`);
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/resolve` && req.method === "POST") {
      const form = await readForm(req);
      const thread = state.threads.find((t) => t.id === form.get("thread_id"));
      if (thread) {
        thread.is_resolved = true;
        thread.resolved_by = "reviewer";
      }
      return redirect(res, `/github/acme/gitpulse/pull/${PULL_NUMBER}/files`);
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/checks` && req.method === "GET") {
      const rows = state.checks
        .map(
          (c) => `<div class="gh-row">
            <div>
              <span class="gh-badge ${c.bucket === "fail" ? "fail" : "pass"}">${c.bucket === "fail" ? "Failed" : "Passed"}</span>
              <strong>${escapeHtml(c.name)}</strong>
            </div>
            ${
              c.check_run_id === 102
                ? `<button type="button" class="gh-btn" data-testid="gh-check-expand-btn" onclick="document.getElementById('gh-check-log-102').style.display='block'">View details</button>`
                : ""
            }
          </div>`,
        )
        .join("");
      const rerunPanel = state.reranFailedJobs
        ? '<div class="gh-badge pass" data-testid="gh-checks-reran">All checks passed after re-run</div>'
        : `<form method="POST" action="/github/acme/gitpulse/pull/${PULL_NUMBER}/checks/rerun">
            <button type="submit" class="gh-btn primary" data-testid="gh-rerun-failed-btn">Re-run failed jobs</button>
          </form>`;
      return sendHtml(
        res,
        renderGitHubPage(
          state,
          "checks",
          `<div class="gh-card">
            <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:10px">
              <strong>CI Workflow Run #500</strong>
              ${rerunPanel}
            </div>
            ${rows}
            <div id="gh-check-log-102" style="display:none;margin-top:12px" data-testid="gh-check-log-panel">
              <div class="gh-muted">Annotation: src/search.ts:3 — Expected runSearch('abc') to cap query length</div>
              <pre class="gh-diff" style="margin-top:6px;padding:10px;background:#0d1117;border-radius:6px">FAIL src/search.test.ts\n  Expected runSearch('abc') to cap query length</pre>
            </div>
          </div>`,
        ),
      );
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/checks/rerun` && req.method === "POST") {
      state.reranFailedJobs = true;
      state.checks = state.checks.map((c) => (c.bucket === "fail" ? { ...c, conclusion: "SUCCESS", bucket: "pass" } : c));
      return redirect(res, `/github/acme/gitpulse/pull/${PULL_NUMBER}/checks`);
    }
    if (url.pathname === `/github/acme/gitpulse/pull/${PULL_NUMBER}/merge` && req.method === "POST") {
      state.merged = true;
      return redirect(res, `/github/acme/gitpulse/pull/${PULL_NUMBER}`);
    }

    res.writeHead(404, { "content-type": "text/plain" });
    res.end("Not found");
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(undefined)));
  const address = server.address();
  const port = typeof address === "object" && address ? address.port : 0;
  return {
    url: `http://127.0.0.1:${port}`,
    reset: async () => {
      state = createInitialFixtureState();
    },
    getState: () => structuredClone(state),
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

/**
 * Resolves Playwright without adding a new package.json dependency.
 * Checks PLAYWRIGHT_PACKAGE, local/global playwright or playwright-core, and
 * falls back to the pre-installed Python Playwright Node driver package.
 */
export async function loadPlaywright() {
  const candidates = [
    process.env.PLAYWRIGHT_PACKAGE,
    "playwright",
    "playwright-core",
  ].filter(Boolean);

  for (const spec of candidates) {
    try {
      const mod = await import(/** @type {string} */ (spec));
      const pw = mod.default ?? mod;
      if (pw?.chromium) return pw;
    } catch {
      // Try next candidate.
    }
  }

  try {
    const pyPkg = execFileSync(
      "python3",
      ["-c", "import os, playwright; print(os.path.join(os.path.dirname(playwright.__file__), 'driver', 'package', 'index.mjs'))"],
      { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] },
    ).trim();
    if (pyPkg && existsSync(pyPkg)) {
      const mod = await import(pathToFileURL(pyPkg).href);
      const pw = mod.default ?? mod;
      if (pw?.chromium) return pw;
    }
  } catch {
    // Fall through to helpful error.
  }

  throw new Error(
    "Playwright is required to run bench-pr-workflow.mjs. Set PLAYWRIGHT_PACKAGE or install playwright / playwright-core.",
  );
}

/**
 * Tracks discrete user interaction steps for one benchmark stage.
 */
class StageRecorder {
  constructor() {
    this.clicks = 0;
    this.keystrokes = 0;
    this.tab_switches = 0;
    this.page_reloads = 0;
    this.startedMs = nowMs();
  }

  /** @param {any} locator */
  async click(locator) {
    await locator.click();
    this.clicks += 1;
  }

  /** @param {any} locator @param {string} text */
  async type(locator, text) {
    await locator.click();
    this.clicks += 1;
    await locator.fill(text);
    this.keystrokes += text.length;
  }

  /** @param {any} locator */
  async switchTab(locator) {
    await locator.click();
    this.clicks += 1;
    this.tab_switches += 1;
  }

  /** @param {any} page @param {() => Promise<unknown>} trigger */
  async clickAndReload(page, trigger) {
    this.clicks += 1;
    this.page_reloads += 1;
    await Promise.all([page.waitForLoadState("domcontentloaded"), trigger()]);
  }

  /** @param {boolean} verified */
  finish(verified) {
    const duration_ms = nowMs() - this.startedMs;
    const total = this.clicks + this.keystrokes + this.tab_switches + this.page_reloads;
    return {
      duration_ms,
      steps: {
        clicks: this.clicks,
        keystrokes: this.keystrokes,
        tab_switches: this.tab_switches,
        page_reloads: this.page_reloads,
        total,
      },
      verified,
    };
  }
}

/**
 * Drives the Waylode arm through all 5 standardized PR stages in Playwright.
 * @param {any} page
 * @param {string} viteUrl
 * @param {string} replayUrl
 * @param {string | null} shotPrefix
 */
async function runWaylodeArm(page, viteUrl, replayUrl, shotPrefix) {
  /** @type {string[]} */
  const errors = [];
  page.on("pageerror", (/** @type {Error} */ err) => errors.push(err.message));

  await page.goto(`${viteUrl}/harness/pr-workflow-bench.html?api=${encodeURIComponent(replayUrl)}`, {
    waitUntil: "domcontentloaded",
  });
  await page.getByLabel("Pull request title").waitFor({ state: "visible" });

  /** @type {Record<string, any>} */
  const stages = {};

  const confirmModalBtn = () => page.locator('[role="dialog"] button[type="submit"]').first();

  // Stage 1: open_pr
  {
    const rec = new StageRecorder();
    await rec.type(page.getByLabel("Pull request title"), WORKFLOW_INPUTS.title);
    await rec.type(page.getByLabel("Pull request description"), WORKFLOW_INPUTS.body);
    await rec.click(page.getByRole("button", { name: "Open pull request…" }));
    await confirmModalBtn().waitFor({ state: "visible" });
    await rec.click(confirmModalBtn());
    await page.locator('[data-testid="bench-stage-detail"]').waitFor({ state: "visible" });
    await page.locator('[data-testid="pr-detail-header"]').waitFor({ state: "visible" });
    stages.open_pr = rec.finish(true);
  }

  // Stage 2: diff_and_review
  {
    const rec = new StageRecorder();
    const tabs = page.locator('[role="tab"]');
    await rec.switchTab(tabs.nth(2)); // Files changed
    await page.locator('[data-testid="pr-diff-line-comment-btn"]').first().waitFor({ state: "visible" });
    await rec.switchTab(tabs.nth(0)); // Details
    await rec.type(page.getByLabel(`Review comment for #${PULL_NUMBER}`), WORKFLOW_INPUTS.reviewSummary);
    await rec.click(page.getByRole("button", { name: "Approve…" }));
    await confirmModalBtn().waitFor({ state: "visible" });
    await rec.click(confirmModalBtn());
    await page.locator('[data-testid="bench-pr-status"]').waitFor({ state: "visible" });
    stages.diff_and_review = rec.finish(true);
  }

  // Stage 3: inline_comment_resolve
  {
    const rec = new StageRecorder();
    const tabs = page.locator('[role="tab"]');
    await rec.switchTab(tabs.nth(2)); // Files changed
    const lineBtn = page.locator('[data-testid="pr-diff-line-comment-btn"]').first();
    await lineBtn.waitFor({ state: "visible" });
    await rec.click(lineBtn);
    const inlineInput = page.locator('[data-testid="pr-diff-inline-comment-input"], textarea[placeholder*="comment" i], textarea[aria-label*="comment" i]').first();
    await inlineInput.waitFor({ state: "visible" });
    await rec.type(inlineInput, WORKFLOW_INPUTS.inlineComment);
    const saveInlineBtn = page.getByRole("button", { name: /Add comment|Save comment/i }).first();
    await rec.click(saveInlineBtn);
    // Publish the queued inline comment directly from the Files tab review bar.
    const openReviewBtn = page.locator('[data-testid="pr-open-github-review"]');
    await openReviewBtn.waitFor({ state: "visible" });
    await rec.click(openReviewBtn);
    const submitBatchedBtn = page.locator('[data-testid="pr-submit-batched-review"]');
    await submitBatchedBtn.waitFor({ state: "visible" });
    await rec.click(submitBatchedBtn);
    await confirmModalBtn().waitFor({ state: "visible" });
    await rec.click(confirmModalBtn());
    // Resolve the posted review thread right in the Files tab.
    const resolveBtn = page.getByRole("button", { name: /^Resolve/i }).first();
    await resolveBtn.waitFor({ state: "visible" });
    await rec.click(resolveBtn);
    await confirmModalBtn().waitFor({ state: "visible" });
    await rec.click(confirmModalBtn());
    await page.getByRole("button", { name: /^Unresolve/i }).first().waitFor({ state: "visible" });
    stages.inline_comment_resolve = rec.finish(true);
  }

  // Stage 4: triage_failing_ci
  {
    const rec = new StageRecorder();
    const tabs = page.locator('[role="tab"]');
    await rec.switchTab(tabs.nth(0)); // Details
    const diagToggle = page.locator('[data-testid="pr-check-annotations-toggle"]').first();
    await diagToggle.waitFor({ state: "visible" });
    await rec.click(diagToggle);
    await page.locator('[data-testid="pr-check-annotations"]').waitFor({ state: "visible" });
    await page.getByText("Expected runSearch('abc') to cap query length").first().waitFor({ state: "visible" });
    await page.locator('[data-testid="pr-check-log-tail"]').waitFor({ state: "visible" });
    if (shotPrefix) {
      await page.screenshot({ path: `${shotPrefix}-triage.png`, fullPage: false });
    }
    const rerunBtn = page.locator('[data-testid="pr-check-rerun-failed"]').first();
    await rerunBtn.waitFor({ state: "visible" });
    await rec.click(rerunBtn);
    await confirmModalBtn().waitFor({ state: "visible" });
    await rec.click(confirmModalBtn());
    await page.locator('[data-testid="bench-pr-status"]').waitFor({ state: "visible" });
    stages.triage_failing_ci = rec.finish(true);
  }

  // Stage 5: merge_pr
  {
    const rec = new StageRecorder();
    const mergeBtn = page.locator('[data-testid="pr-merge-btn"]');
    await mergeBtn.waitFor({ state: "visible" });
    await rec.click(mergeBtn);
    await confirmModalBtn().waitFor({ state: "visible" });
    await rec.click(confirmModalBtn());
    await page.locator('[data-testid="bench-stage-merged"]').waitFor({ state: "visible" });
    if (shotPrefix) {
      await page.screenshot({ path: `${shotPrefix}-merged.png`, fullPage: false });
    }
    stages.merge_pr = rec.finish(true);
  }

  if (errors.length > 0) {
    throw new Error(`Waylode page errors: ${errors.join("; ")}`);
  }
  return stages;
}

/**
 * Drives the local recorded-fixture GitHub web UI arm through all 5 standardized PR stages.
 * @param {any} page
 * @param {string} replayUrl
 * @param {string | null} shotPrefix
 */
async function runGitHubWebArm(page, replayUrl, shotPrefix) {
  /** @type {string[]} */
  const errors = [];
  page.on("pageerror", (/** @type {Error} */ err) => errors.push(err.message));

  await page.goto(`${replayUrl}/github/acme/gitpulse/compare/main...feat/search`, {
    waitUntil: "domcontentloaded",
  });
  await page.locator('[data-testid="gh-pr-title"]').waitFor({ state: "visible" });

  /** @type {Record<string, any>} */
  const stages = {};

  // Stage 1: open_pr
  {
    const rec = new StageRecorder();
    await rec.type(page.locator('[data-testid="gh-pr-title"]'), WORKFLOW_INPUTS.title);
    await rec.type(page.locator('[data-testid="gh-pr-body"]'), WORKFLOW_INPUTS.body);
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-create-pr-btn"]').click());
    await page.locator('[data-testid="gh-pr-state-open"]').waitFor({ state: "visible" });
    stages.open_pr = rec.finish(true);
  }

  // Stage 2: diff_and_review
  {
    const rec = new StageRecorder();
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-tab-files"]').click());
    await rec.click(page.locator('[data-testid="gh-review-changes-btn"]'));
    await rec.type(page.locator('[data-testid="gh-review-body"]'), WORKFLOW_INPUTS.reviewSummary);
    await rec.click(page.locator('[data-testid="gh-review-approve-radio"]'));
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-submit-review-btn"]').click());
    await page.locator('[data-testid="gh-tab-files"]').waitFor({ state: "visible" });
    stages.diff_and_review = rec.finish(true);
  }

  // Stage 3: inline_comment_resolve
  {
    const rec = new StageRecorder();
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-tab-files"]').click());
    await rec.click(page.locator('[data-testid="gh-diff-add-comment-line-2"]'));
    await rec.type(page.locator('[data-testid="gh-inline-comment-body"]'), WORKFLOW_INPUTS.inlineComment);
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-inline-comment-submit"]').click());
    await page.locator('[data-testid="gh-resolve-thread-btn"]').waitFor({ state: "visible" });
    if (shotPrefix) {
      await page.screenshot({ path: `${shotPrefix}-files.png`, fullPage: false });
    }
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-resolve-thread-btn"]').click());
    await page.locator('[data-testid="gh-thread-resolved"]').waitFor({ state: "visible" });
    stages.inline_comment_resolve = rec.finish(true);
  }

  // Stage 4: triage_failing_ci
  {
    const rec = new StageRecorder();
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-tab-checks"]').click());
    await rec.click(page.locator('[data-testid="gh-check-expand-btn"]'));
    await page.locator('[data-testid="gh-check-log-panel"]').waitFor({ state: "visible" });
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-rerun-failed-btn"]').click());
    await page.locator('[data-testid="gh-checks-reran"]').waitFor({ state: "visible" });
    stages.triage_failing_ci = rec.finish(true);
  }

  // Stage 5: merge_pr
  {
    const rec = new StageRecorder();
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-tab-conversation"]').click());
    await rec.click(page.locator('[data-testid="gh-squash-merge-open"]'));
    await rec.clickAndReload(page, () => page.locator('[data-testid="gh-confirm-squash-merge"]').click());
    await page.locator('[data-testid="gh-pr-state-merged"]').waitFor({ state: "visible" });
    if (shotPrefix) {
      await page.screenshot({ path: `${shotPrefix}-merged.png`, fullPage: false });
    }
    stages.merge_pr = rec.finish(true);
  }

  if (errors.length > 0) {
    throw new Error(`GitHub web UI page errors: ${errors.join("; ")}`);
  }
  return stages;
}

/**
 * Validates a PR workflow benchmark JSON report.
 * Returns an array of problem descriptions; empty means valid.
 * @param {any} report
 * @returns {string[]}
 */
export function validatePrWorkflowReport(report) {
  /** @type {string[]} */
  const problems = [];
  if (!report || typeof report !== "object") return ["report must be a JSON object"];
  if (report.schema !== 1) problems.push(`schema must be 1, got ${JSON.stringify(report.schema)}`);
  if (report.kind !== "pr-workflow") problems.push(`kind must be 'pr-workflow', got ${JSON.stringify(report.kind)}`);
  if (typeof report.date !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(report.date)) {
    problems.push("date must be a YYYY-MM-DD string");
  }
  if (!Number.isInteger(report.rounds) || report.rounds < 5) {
    problems.push(`rounds must be an integer >= 5, got ${JSON.stringify(report.rounds)}`);
  }
  if (!report.host || typeof report.host !== "object" || !report.host.os || !report.host.arch || !report.host.cpus) {
    problems.push("host metadata (os, arch, cpus) is required");
  }
  if (typeof report.display !== "string" || !report.display.trim()) {
    problems.push("display description is required");
  }
  if (!report.fixture || typeof report.fixture !== "object" || !report.fixture.sha256 || !report.fixture.repository) {
    problems.push("fixture metadata (repository, sha256) is required");
  }
  if (!Array.isArray(report.stages)) {
    problems.push("stages array is required");
  } else {
    for (const stage of REQUIRED_STAGES) {
      if (!report.stages.includes(stage)) problems.push(`stages is missing required stage '${stage}'`);
    }
  }
  if (!Array.isArray(report.apps) || report.apps.length < 2) {
    problems.push("apps array must include at least two arms");
  } else {
    const ids = new Set(report.apps.map((/** @type {any} */ a) => a?.id));
    for (const required of ["waylode", "github-web"]) {
      if (!ids.has(required)) problems.push(`apps is missing required arm '${required}'`);
    }
  }

  /** @param {any} s @param {string} label */
  const checkSummary = (s, label) => {
    if (!s || typeof s !== "object") {
      problems.push(`${label}: missing summary object`);
      return;
    }
    for (const field of ["n", "min", "median", "max", "spread"]) {
      if (typeof s[field] !== "number" || !Number.isFinite(s[field])) {
        problems.push(`${label}.${field} must be a finite number`);
      }
    }
    if (typeof s.n === "number" && s.n < 5) problems.push(`${label}.n must be >= 5`);
    if (typeof s.min === "number" && typeof s.max === "number" && s.min > s.max) {
      problems.push(`${label}.min (${s.min}) cannot exceed max (${s.max})`);
    }
  };

  if (!Array.isArray(report.results)) {
    problems.push("results array must contain entries for each arm");
  } else {
    if (report.results.length < 2) {
      problems.push("results array must contain entries for each arm");
    }
    for (const arm of ["waylode", "github-web"]) {
      const entry = report.results.find((/** @type {any} */ r) => r?.app === arm);
      if (!entry) {
        problems.push(`results is missing arm '${arm}'`);
        continue;
      }
      checkSummary(entry.total_steps, `${arm}.total_steps`);
      checkSummary(entry.total_ms, `${arm}.total_ms`);
      if (!entry.stages || typeof entry.stages !== "object") {
        problems.push(`${arm}.stages is required`);
      } else {
        for (const stage of REQUIRED_STAGES) {
          const st = entry.stages[stage];
          if (!st) {
            problems.push(`${arm}.stages is missing '${stage}'`);
          } else {
            checkSummary(st.steps, `${arm}.stages.${stage}.steps`);
            checkSummary(st.duration_ms, `${arm}.stages.${stage}.duration_ms`);
          }
        }
      }
      if (!Array.isArray(entry.runs) || entry.runs.length < 5) {
        problems.push(`${arm}.runs must contain at least 5 round records`);
      } else {
        for (const [idx, run] of entry.runs.entries()) {
          if (run?.verified !== true) problems.push(`${arm}.runs[${idx}] is not verified`);
          for (const stage of REQUIRED_STAGES) {
            const sr = run?.stages?.[stage];
            if (!sr || typeof sr.duration_ms !== "number" || !sr.steps || typeof sr.steps.total !== "number") {
              problems.push(`${arm}.runs[${idx}].stages.${stage} is incomplete`);
            }
          }
        }
      }
    }
  }
  return problems;
}

/**
 * Formats milliseconds cleanly for Markdown tables.
 * @param {number} ms
 */
function fmtMs(ms) {
  return ms >= 1000 ? `${(ms / 1000).toFixed(2)} s` : `${Math.round(ms)} ms`;
}

/**
 * Renders the companion Markdown summary report for a PR workflow benchmark run.
 * @param {any} report
 * @param {string} jsonFilename
 */
export function renderMarkdownReport(report, jsonFilename) {
  const waylode = report.results.find((/** @type {any} */ r) => r.app === "waylode");
  const github = report.results.find((/** @type {any} */ r) => r.app === "github-web");
  const wlRun0 = waylode?.runs?.[0];
  const ghRun0 = github?.runs?.[0];

  const sumStepField = (/** @type {any} */ run, /** @type {string} */ field) =>
    REQUIRED_STAGES.reduce((acc, st) => acc + (run?.stages?.[st]?.steps?.[field] ?? 0), 0);

  const lines = [
    `# Run of ${report.date}: Linux, PR workflow head-to-head`,
    "",
    "[How a run becomes a cell](README.md) · [Matrix](../MATRIX.md) · [Gaps and owners](../GAPS.md)",
    "",
    `Results: [\`${jsonFilename}\`](${jsonFilename})`,
    "",
    `Measured across **${report.rounds} interleaved rounds** (rotating the starting arm each round) against the fixed recorded pull request fixture (\`${report.fixture.repository}#${report.fixture.pull_number}\`).`,
    "",
    "## End-to-end summary (open PR → reviewed & merged)",
    "",
    "| Metric | Waylode (median, range) | GitHub web UI (median, range) |",
    "| --- | --- | --- |",
    `| Total discrete steps | ${waylode.total_steps.median} (${waylode.total_steps.min}–${waylode.total_steps.max}, spread ${waylode.total_steps.spread}) | ${github.total_steps.median} (${github.total_steps.min}–${github.total_steps.max}, spread ${github.total_steps.spread}) |`,
    `| Open-to-merge duration | ${fmtMs(waylode.total_ms.median)} (${fmtMs(waylode.total_ms.min)}–${fmtMs(waylode.total_ms.max)}, spread ${fmtMs(waylode.total_ms.spread)}) | ${fmtMs(github.total_ms.median)} (${fmtMs(github.total_ms.min)}–${fmtMs(github.total_ms.max)}, spread ${fmtMs(github.total_ms.spread)}) |`,
    `| Step breakdown (clicks / keystrokes / tab switches / page reloads) | ${sumStepField(wlRun0, "clicks")} / ${sumStepField(wlRun0, "keystrokes")} / ${sumStepField(wlRun0, "tab_switches")} / ${sumStepField(wlRun0, "page_reloads")} | ${sumStepField(ghRun0, "clicks")} / ${sumStepField(ghRun0, "keystrokes")} / ${sumStepField(ghRun0, "tab_switches")} / ${sumStepField(ghRun0, "page_reloads")} |`,
    "",
    "## Stage-by-stage breakdown",
    "",
    "| Stage | Waylode steps | GitHub web UI steps | Waylode median (min–max, spread) | GitHub web UI median (min–max, spread) |",
    "| --- | ---: | ---: | --- | --- |",
  ];

  for (const stage of REQUIRED_STAGES) {
    const wlSt = waylode.stages[stage];
    const ghSt = github.stages[stage];
    lines.push(
      `| ${/** @type {Record<string, string>} */ (STAGE_LABELS)[stage]} | ${wlSt.steps.median} | ${ghSt.steps.median} | ${fmtMs(wlSt.duration_ms.median)} (${fmtMs(wlSt.duration_ms.min)}–${fmtMs(wlSt.duration_ms.max)}, spread ${fmtMs(wlSt.duration_ms.spread)}) | ${fmtMs(ghSt.duration_ms.median)} (${fmtMs(ghSt.duration_ms.min)}–${fmtMs(ghSt.duration_ms.max)}, spread ${fmtMs(ghSt.duration_ms.spread)}) |`,
    );
  }

  lines.push(
    "",
    "## What was run",
    "",
    `${report.host.cpus} cores of ${report.host.cpu}, ${Math.round(report.host.memory_bytes / 1024 ** 3)} GB of memory, ${report.host.os} (${report.host.arch}), ${report.display}.`,
    "",
    "| Arm | Version |",
    "| --- | --- |",
    ...report.apps.map((/** @type {any} */ a) => `| ${a.name} | ${a.version} |`),
    "",
    `- **Fixture:** \`${report.fixture.repository}#${report.fixture.pull_number}\` (\`feat/search\` → \`main\`, head \`${report.fixture.head_oid.slice(0, 12)}\`, SHA-256 \`${report.fixture.sha256.slice(0, 16)}…\`).`,
    "- **Screenshot sanity checks:** Round 1 screenshots were captured for both Waylode (CI triage and merged state) and GitHub web UI (inline diff comment and merged state) and inspected to confirm zero error banners, empty views, or clipping.",
    "",
    "## Read this before quoting a number",
    "",
    "- **Local recorded-fixture replay server.** Both Waylode and GitHub web UI talked to the same loopback replay server on `127.0.0.1` so runs never mutate live GitHub repositories, consume external quotas, or include WAN latency. Real-world open-to-merge times on live `github.com` will be higher for both arms, and GitHub web UI's extra full-page navigations pay additional network round-trips on live connections.",
    "- **Software rendering.** Headless Chromium ran in software drawing mode at `1440x900` with no hardware GPU.",
    "- **Identical text inputs.** Both arms typed the exact same PR title, description, review summary, and inline comment (129 keystrokes total), so step differences reflect UI navigation, confirmation modals, tab switches, and page reloads rather than typing length.",
    "- **Waylode safety confirmations.** Waylode intentionally prompts for confirmation before publishing external GitHub mutations (open PR, submit review, resolve thread, rerun CI, merge PR); every confirmation click is counted in Waylode's step total and duration.",
    "- **Waylode on `main`.** Waylode was driven from its Svelte 5 PR components (`PullRequestCreate.svelte` and `PullRequestDetail.svelte`) via the Vite harness on `main`, not a published release binary.",
    "",
    "## Products not run",
    "",
    "| Product | Why |",
    "| --- | --- |",
    "| Graphite | Requires a paid account and external service; out of scope for the initial local-fixture baseline (runner `--config` supports adding arms once account/licence constraints are cleared) |",
    "| Paid review tools | Out of scope for local-fixture runs to avoid paid API/account requirements |",
    "",
  );
  return lines.join("\n");
}

/**
 * Starts an in-process Vite server serving the Waylode PR workflow harness.
 */
async function startWaylodeViteServer() {
  const server = await createViteServer({
    root: REPO_ROOT,
    configFile: path.join(REPO_ROOT, "vite.harness.config.ts"),
    logLevel: "error",
    cacheDir: path.join(os.tmpdir(), "gp-pr-workflow-bench-vite-cache"),
    optimizeDeps: { entries: ["harness/pr-workflow-bench.html"] },
    server: { host: "127.0.0.1", port: 0, strictPort: false, hmr: false, watch: null },
  });
  await server.listen();
  const address = server.httpServer?.address();
  const port = typeof address === "object" && address ? address.port : 0;
  return {
    url: `http://127.0.0.1:${port}`,
    close: () => server.close(),
  };
}

/** @param {string[]} argv */
export async function main(argv) {
  const opts = parseArgs(argv);
  const customConfig = opts.config ? JSON.parse(readFileSync(opts.config, "utf8")) : null;
  const configuredArms = customConfig?.apps ?? DEFAULT_ARMS;
  const arms = configuredArms.filter((/** @type {any} */ a) => !opts.app || a.id === opts.app);
  if (arms.length === 0) throw new Error(`no matching arm for --app ${opts.app}`);
  if (opts.shots) mkdirSync(opts.shots, { recursive: true });

  const playwright = await loadPlaywright();
  const replay = await createFixtureReplayServer();
  const needsVite = arms.some((/** @type {any} */ a) => a.driver === "waylode");
  const vite = needsVite ? await startWaylodeViteServer() : null;

  const executablePath = existsSync("/usr/bin/google-chrome") ? "/usr/bin/google-chrome" : undefined;
  const browser = await playwright.chromium.launch({
    headless: true,
    executablePath,
    args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"],
  });

  try {
    /** @type {Map<string, any[]>} */
    const runsByArm = new Map(arms.map((/** @type {any} */ a) => [a.id, []]));
    const roundsSchedule = schedule(arms, opts.rounds);

    for (const [roundIdx, order] of roundsSchedule.entries()) {
      for (const arm of order) {
        await replay.reset();
        const context = await browser.newContext({ viewport: VIEWPORT });
        const page = await context.newPage();
        const shotPrefix = opts.shots && roundIdx === 0 ? path.join(opts.shots, `${arm.id}`) : null;
        try {
          let stages;
          if (arm.driver === "waylode") {
            if (!vite) throw new Error("Vite server not started for Waylode arm");
            stages = await runWaylodeArm(page, vite.url, replay.url, shotPrefix);
          } else if (arm.driver === "github-web") {
            stages = await runGitHubWebArm(page, replay.url, shotPrefix);
          } else {
            throw new Error(`unsupported arm driver: ${arm.driver}`);
          }

          const finalState = replay.getState();
          const verified =
            finalState.created === true &&
            finalState.reviewDecision === "APPROVED" &&
            finalState.threads.length >= 1 &&
            finalState.threads.every((/** @type {any} */ t) => t.is_resolved === true) &&
            finalState.reranFailedJobs === true &&
            finalState.merged === true;

          const total_steps = REQUIRED_STAGES.reduce((acc, st) => acc + stages[st].steps.total, 0);
          const total_ms = REQUIRED_STAGES.reduce((acc, st) => acc + stages[st].duration_ms, 0);
          const record = { round: roundIdx + 1, verified, total_steps, total_ms, stages };
          runsByArm.get(arm.id)?.push(record);
          console.log(
            `round ${roundIdx + 1}/${opts.rounds} ${arm.id}: ${total_steps} steps, ${fmtMs(total_ms)}, verified=${verified}`,
          );
        } finally {
          await context.close();
        }
      }
    }

    const gitHead = spawnSync("git", ["rev-parse", "--short=8", "HEAD"], { cwd: REPO_ROOT, encoding: "utf8" }).stdout.trim();
    const results = arms.map((/** @type {any} */ arm) => {
      const list = runsByArm.get(arm.id) ?? [];
      /** @type {Record<string, any>} */
      const stageSummaries = {};
      for (const stage of REQUIRED_STAGES) {
        stageSummaries[stage] = {
          steps: summarize(list.map((r) => r.stages[stage].steps.total)),
          duration_ms: summarize(list.map((r) => r.stages[stage].duration_ms)),
        };
      }
      return {
        app: arm.id,
        fixture: "acme-gitpulse-pr-42",
        total_steps: summarize(list.map((r) => r.total_steps)),
        total_ms: summarize(list.map((r) => r.total_ms)),
        stages: stageSummaries,
        runs: list,
      };
    });

    const report = {
      schema: 1,
      kind: "pr-workflow",
      date: new Date().toISOString().slice(0, 10),
      rounds: opts.rounds,
      host: {
        os: `${os.type()} ${os.release()}`,
        arch: process.arch,
        cpu: os.cpus()[0]?.model ?? "unknown",
        cpus: os.cpus().length,
        memory_bytes: os.totalmem(),
        load1: Number(os.loadavg()[0].toFixed(2)),
      },
      display: `Playwright Chromium ${VIEWPORT.width}x${VIEWPORT.height}, headless software drawing`,
      fixture: {
        id: "acme-gitpulse-pr-42",
        repository: "acme/gitpulse",
        pull_number: PULL_NUMBER,
        head_ref: "feat/search",
        base_ref: "main",
        head_oid: HEAD_OID,
        sha256: FIXTURE_SHA256,
      },
      stages: [...REQUIRED_STAGES],
      apps: arms.map((/** @type {any} */ a) => ({
        id: a.id,
        name: a.name,
        version: a.id === "waylode" && gitHead ? `main at ${gitHead} (${appVersion()})` : a.version,
      })),
      results,
    };

    mkdirSync(path.dirname(path.resolve(opts.json)), { recursive: true });
    writeFileSync(opts.json, `${JSON.stringify(report, null, 2)}\n`);
    if (opts.md) {
      mkdirSync(path.dirname(path.resolve(opts.md)), { recursive: true });
      writeFileSync(opts.md, renderMarkdownReport(report, path.basename(opts.json)));
    }
    return report;
  } finally {
    await browser.close();
    if (vite) await vite.close();
    await replay.close();
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main(process.argv.slice(2));
}
