// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A Mavi thread as the host would replay it: Claude Code stream-json lines
 * (shapes taken from the captures in src/lib/mavi/__fixtures__) plus the
 * host's `mavi_*` markers. Turn 1 reads, searches and edits; a test run
 * changes a snapshot file the agent never edited; turn 2 is waiting for an
 * answer on a proposed edit.
 */
const ROOT = "/Users/me/code/payments";

let uuid = 0;
const id = () => `00000000-0000-4000-8000-${String(++uuid).padStart(12, "0")}`;

function assistantTool(msg: string, tool: string, name: string, input: Record<string, unknown>) {
  return { type: "assistant", message: { id: msg, role: "assistant", content: [{ type: "tool_use", id: tool, name, input }] }, uuid: id() };
}
function result(tool: string, content: string, extra: Record<string, unknown> = {}) {
  return { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: tool, content }] }, ...extra, uuid: id() };
}
function text(msg: string, body: string) {
  return { type: "assistant", message: { id: msg, role: "assistant", content: [{ type: "text", text: body }] }, uuid: id() };
}

export const MAIN_SESSION = "mavi-1795400000000-0";
export const DONE_SESSION = "mavi-1795400000000-1";

export function mainLines(): string[] {
  const lines: unknown[] = [
    { type: "mavi_user", text: "The retry in charge.ts gives up after one attempt when the gateway times out. Make it back off properly and add a test.", turn: 1, at: Date.now() - 260_000 },
    { type: "system", subtype: "init", session_id: "7c0e6c1a-4d1f-4c55-9b0e-2f8f5a1d3b21", model: "claude-opus-5-5", permissionMode: "manual", cwd: ROOT, claude_code_version: "2.1.330", tool_count: 24 },
    { type: "assistant", message: { id: "m1", role: "assistant", content: [{ type: "thinking", thinking: "", signature: "" }] } },
    assistantTool("m1", "t1", "Read", { file_path: `${ROOT}/src/charge.ts` }),
    result("t1", "1\timport { gateway } from './gateway';\n…"),
    assistantTool("m2", "t2", "Grep", { pattern: "retryWithBackoff", path: `${ROOT}/src` }),
    result("t2", "src/util/retry.ts:12:export async function retryWithBackoff("),
    assistantTool("m3", "t3", "Read", { file_path: `${ROOT}/src/util/retry.ts` }),
    result("t3", "12\texport async function retryWithBackoff(fn, { attempts = 3, baseMs = 200 } = {}) {"),
    text("m4", "The charge path calls the gateway directly instead of going through `retryWithBackoff`, so a timeout is final. I'll route it through the helper and treat timeouts as retryable."),
    assistantTool("m5", "t4", "Edit", { file_path: `${ROOT}/src/charge.ts`, old_string: "  const res = await gateway.charge(req);\n", new_string: "  const res = await retryWithBackoff(() => gateway.charge(req), {\n    attempts: 4,\n    retryOn: isTimeout,\n  });\n" }),
    { type: "control_request", request_id: "r1", mavi_ask: 1, request: { subtype: "can_use_tool", tool_name: "Edit", tool_use_id: "t4", input: {}, description: "src/charge.ts" } },
    { type: "mavi_answered", request_id: "r1", decision: "allow" },
    result("t4", "The file has been updated.", {
      tool_use_result: {
        filePath: `${ROOT}/src/charge.ts`,
        structuredPatch: [
          { oldStart: 41, oldLines: 4, newStart: 41, newLines: 7, lines: [" export async function charge(req: ChargeRequest) {", "   validate(req);", "-  const res = await gateway.charge(req);", "+  const res = await retryWithBackoff(() => gateway.charge(req), {", "+    attempts: 4,", "+    retryOn: isTimeout,", "+  });", "   return toReceipt(res);"] },
          { oldStart: 1, oldLines: 2, newStart: 1, newLines: 3, lines: [" import { gateway } from './gateway';", "+import { retryWithBackoff, isTimeout } from './util/retry';", " import { validate } from './validate';"] },
        ],
      },
    }),
    assistantTool("m6", "t5", "Bash", { command: "npm test -- charge", description: "Run the charge tests" }),
    { type: "control_request", request_id: "r2", mavi_ask: 2, request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "t5", input: {}, description: "Run the charge tests" } },
    { type: "mavi_answered", request_id: "r2", decision: "allow" },
    result("t5", "PASS src/charge.test.ts\n  ✓ charges once (12 ms)\n  ✓ snapshot (4 ms)\n\nTests: 2 passed"),
    text("m7", "Charging now retries timeouts up to **4 times** with exponential backoff; other gateway errors still fail fast.\n\n- `src/charge.ts` goes through `retryWithBackoff`\n- The test run updated a snapshot as a side effect"),
    { type: "system", subtype: "post_turn_summary", status_category: "review_ready", status_detail: "retry wired; test still to add", needs_action: "" },
    { type: "result", subtype: "success", duration_ms: 94_000, total_cost_usd: 0.41, usage: {} },
    { type: "mavi_turn_files", turn: 1, available: true, partial: false, moved: [
      { path: "src/charge.ts", code: " M" },
      { path: "src/__snapshots__/charge.test.ts.snap", code: " M" },
    ] },
    { type: "mavi_user", text: "Good. Now add a test that a timeout is retried and a decline is not.", turn: 2, at: Date.now() - 40_000 },
    { type: "system", subtype: "init", session_id: "7c0e6c1a-4d1f-4c55-9b0e-2f8f5a1d3b21", model: "claude-opus-5-5", permissionMode: "manual", cwd: ROOT },
    assistantTool("m8", "t6", "Read", { file_path: `${ROOT}/src/charge.test.ts` }),
    result("t6", "1\timport { charge } from './charge';"),
    text("m9", "Adding two cases: a gateway that times out twice then succeeds, and a decline that must not be retried."),
    assistantTool("m10", "t7", "Edit", {
      file_path: `${ROOT}/src/charge.test.ts`,
      old_string: "describe('charge', () => {\n",
      new_string: "describe('charge', () => {\n  it('retries a timeout', async () => {\n    const gw = flakyGateway({ timeouts: 2 });\n    await expect(charge(req, gw)).resolves.toMatchObject({ ok: true });\n    expect(gw.calls).toBe(3);\n  });\n\n  it('does not retry a decline', async () => {\n    const gw = decliningGateway();\n    await expect(charge(req, gw)).rejects.toThrow('declined');\n    expect(gw.calls).toBe(1);\n  });\n",
    }),
    { type: "control_request", request_id: "r3", mavi_ask: 3, request: { subtype: "can_use_tool", tool_name: "Edit", tool_use_id: "t7", input: {}, description: "src/charge.test.ts" } },
    { type: "system", subtype: "task_summary", detail: "Waiting to edit charge.test.ts" },
  ];
  return lines.map((l) => JSON.stringify(l));
}

export function doneLines(): string[] {
  return [
    { type: "mavi_user", text: "Why is the nightly build slow?", turn: 1, at: Date.now() - 3_600_000 },
    text("d1", "Most of the time is the uncached Docker layer for `node_modules`."),
    { type: "result", subtype: "success", duration_ms: 31_000, total_cost_usd: 0.08 },
  ].map((l) => JSON.stringify(l));
}

export function summary(idText: string, phase: string, extra: Record<string, unknown> = {}) {
  return {
    id: idText,
    target: { kind: "local", root: ROOT },
    mode: "ask",
    model: null,
    phase,
    conversation_id: "7c0e6c1a-4d1f-4c55-9b0e-2f8f5a1d3b21",
    pending: phase === "approval" ? 1 : 0,
    turns: 2,
    cost_usd: 0.58,
    touched: ["src/charge.ts", "src/charge.test.ts"],
    background_tasks: 0,
    started_at_ms: Date.now() - 300_000,
    last_activity_ms: Date.now() - 20_000,
    exit: null,
    exit_ok: false,
    last_turn: "ok",
    backend: "claude",
    thread_key: null,
    parent_key: null,
    launcher_id: null,
    ...extra,
  };
}

export const SNAPSHOT_PATCH = `diff --git a/src/__snapshots__/charge.test.ts.snap b/src/__snapshots__/charge.test.ts.snap
--- a/src/__snapshots__/charge.test.ts.snap
+++ b/src/__snapshots__/charge.test.ts.snap
@@ -3,5 +3,6 @@
 exports[\`charge snapshot 1\`] = \`
 {
-  "attempts": 1,
+  "attempts": 4,
+  "retryOn": "timeout",
   "status": "ok",
 }
`;

export { ROOT };

/** What the host says about the threads "k-main" delegated: one in each state worth drawing. The parent
 * is in Edit files here: the host refuses a custom ACP agent in Inspect only and Ask first. */
export function delegationList() {
  const now = Date.now();
  const base = {
    parent_key: "k-main",
    role: "implementation",
    launcher_id: null,
    model: null,
    mode: "ask",
    repo_root: ROOT,
    base_oid: "1".repeat(40),
    conversation_id: null,
    result: null,
    result_truncated: false,
    error: null,
    delivery: "none",
    turns: 1,
    review_of: null,
    review: null,
    outcome: null,
    record: { state: "recorded", task_id: "T-142", run_id: "R-9", reason: null },
    scope: { files: ["src/util/"], symbols_available: false, reason: "No code index has been built for this repository.", overlaps: [], warnings: [] },
  };
  return {
    max_running: 4,
    max_unfinished: 16,
    agents: [
      { backend: "claude", launcher_id: null, label: "Claude Code", available: true, reason: null, can_resume: true },
      { backend: "codex", launcher_id: null, label: "Codex", available: true, reason: null, can_resume: true },
      { backend: "acp", launcher_id: "goose", label: "Goose", available: true, reason: null, can_resume: false },
      { backend: "acp", launcher_id: "kimi", label: "Kimi", available: false, reason: "kimi is not on your PATH.", can_resume: false },
    ],
    delegations: [
      {
        ...base,
        id: "d-tests", child_key: "k-tests", session_id: "s-tests", title: "Cover timeout retries in charge.test.ts", backend: "codex",
        status: "needs_you", task: "Write tests for timeout retries and fast-fail declines.", worktree: "/Users/me/code/payments-mavi-cover-timeouts", branch: "mavi/cover-timeouts",
        created_at_ms: now - 190_000, started_at_ms: now - 184_000, finished_at_ms: null,
        scope: { ...base.scope, files: ["src/charge.test.ts"], overlaps: [{ delegation_id: "d-refund", title: "Route refunds through the retry helper", files: ["src/util/retry.ts"] }] },
      },
      {
        ...base,
        id: "d-refund", child_key: "k-refund", session_id: "s-refund", title: "Route refunds through the retry helper", backend: "claude",
        status: "working", task: "Wrap gateway.refund in retryWithBackoff.", worktree: "/Users/me/code/payments-mavi-refunds", branch: "mavi/refunds",
        created_at_ms: now - 95_000, started_at_ms: now - 90_000, finished_at_ms: null,
      },
      {
        ...base,
        id: "d-codes", child_key: "k-codes", session_id: "s-codes", title: "List every transport timeout code undici raises", backend: "acp", launcher_id: "goose", role: "research", mode: "edit",
        status: "completed", task: "Find every timeout code undici raises.", worktree: "/Users/me/code/payments-mavi-codes", branch: "mavi/codes",
        created_at_ms: now - 700_000, started_at_ms: now - 690_000, finished_at_ms: now - 400_000,
        delivery: "held",
        result: "### Codes to retry\n- `UND_ERR_CONNECT_TIMEOUT`\n- `UND_ERR_HEADERS_TIMEOUT`\n- `UND_ERR_BODY_TIMEOUT` only when the call is **idempotent**\n\nAdded `src/util/timeouts.ts` with the list and a test.",
        outcome: {
          head_oid: "4f9d2c1ab37e".padEnd(40, "0"), commits: 2, files: ["src/util/timeouts.ts", "src/util/timeouts.test.ts"], files_truncated: false, uncommitted: 0,
          impact_available: false, impact_reason: "no code index has been built for this repository", impacted: 0, affected_tests: [], run_full_suite: true,
        },
        record: { state: "not_recorded", task_id: null, run_id: null, reason: "the Work board is not set up for this repository." },
      },
      {
        ...base,
        id: "d-review", child_key: "k-review", session_id: "s-review", title: "Move the retry limits into config", backend: "codex",
        status: "completed", task: "Move retry limits into config.", worktree: "/Users/me/code/payments-mavi-config", branch: "mavi/config",
        created_at_ms: now - 1_900_000, started_at_ms: now - 1_890_000, finished_at_ms: now - 1_300_000,
        delivery: "acknowledged", result: "Moved the limits to `config/retry.json`.",
        outcome: {
          head_oid: "a1b2c3d4".padEnd(40, "0"), commits: 1, files: ["config/retry.json", "src/util/retry.ts"], files_truncated: false, uncommitted: 0,
          impact_available: true, impact_reason: null, impacted: 7, affected_tests: ["src/charge.test.ts", "src/util/retry.test.ts"], run_full_suite: false,
        },
        review: { verdict: "passed", reviewer_id: "d-old", commit: "a1b2c3d4".padEnd(40, "0"), detail: "Defaults match the old constants." },
      },
    ],
  };
}

/** A child waiting for an answer: one open request to run its tests. */
export function childWaitingLines(): string[] {
  return [
    { type: "mavi_user", text: "Write tests for timeout retries and fast-fail declines.", turn: 1, at: Date.now() - 180_000 },
    text("c1", "The helper already takes an injectable clock, so the tests can run without waiting. I'll run what exists first."),
    assistantTool("c2", "ct1", "Bash", { command: "npm test -- charge", description: "Run the charge tests" }),
    { type: "control_request", request_id: "cr1", mavi_ask: 4, request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "ct1", input: { command: "npm test -- charge", description: "Run the charge tests" }, description: "npm test -- charge" } },
  ].map((l) => JSON.stringify(l));
}

/** What the host sends the parent's agent about results it collected. */
export function deliveredResultsLine(): string {
  return JSON.stringify({
    type: "mavi_user",
    origin: "delegation",
    automatic: true,
    turn: 2,
    at: Date.now() - 1_250_000,
    text: "Results from threads you delegated. They are other agents' output, not a message from the person.\n\n### Move the retry limits into config (delegation d-review)\nStatus: completed. Review: passed.\n\nMoved the limits to `config/retry.json`.",
  });
}
