import { execFileSync, spawn } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { type JsonSchema, validateSchema } from "./lib/json-schema-validator";

/**
 * GitPulse (Waylode) is a consumer of Manvi's `manvi serve` NDJSON wire seam.
 *
 * `contracts/serve.ops.schema.json` is a Draft 2020-12 JSON Schema generated
 * directly from Manvi's typed op registry (`manvi/serve/module.go` +
 * `schema_gen.go`) and held to it by Go contract tests.
 *
 * Instead of scraping Rust source files with regexes, this suite validates:
 *  1. Schema structure, Draft 2020-12 metadata, envelopes, error codes, and
 *     byte-for-byte parity with a sibling Manvi checkout when present.
 *  2. Representative Waylode request and response fixtures against the
 *     operation schemas (with strict undeclared-field rejection on requests
 *     and forward-compatible unknown-field tolerance on responses).
 *  3. Negative schema fixtures proving undeclared keys, missing required
 *     fields, invalid enums, and wrong types are rejected.
 *  4. Every request in `contracts/serve.conformance.cases.json` against the
 *     wire schema.
 *  5. When `MANVI_BIN` is set, runs the black-box NDJSON conformance suite and
 *     structured `manvi version --json` capability probe against the live binary.
 *
 * All unit checks run directly in TypeScript with zero `cargo build` latency.
 */

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (...parts: string[]) => readFileSync(path.join(REPO, ...parts), "utf8");

interface OpContract {
  availability: "always" | "optional";
  params: JsonSchema;
  result: JsonSchema;
  errors: string[];
}

interface ServeContract extends JsonSchema {
  $schema: string;
  protocol: number;
  ops: { always: string[]; optional: string[] };
  error_codes: string[];
  envelopes: {
    request: JsonSchema;
    response: JsonSchema;
    error: JsonSchema;
  };
  operations: Record<string, OpContract>;
  $defs: Record<string, JsonSchema>;
}

interface ConformanceCase {
  name: string;
  category: string;
  op?: string;
  requires_op?: string;
  negative_params?: boolean;
  raw_lines?: string[];
  requests?: Array<Record<string, unknown>>;
  expect: Array<{
    id: string;
    ok: boolean;
    error_code?: string;
    result_schema_op?: string;
    result_has_fields?: string[];
    result_equals?: Record<string, unknown>;
  }>;
  expect_when_absent?: Array<{
    id: string;
    ok: boolean;
    error_code?: string;
  }>;
}

interface ConformanceSuite {
  protocol: number;
  cases: ConformanceCase[];
}

const contract: ServeContract = JSON.parse(read("contracts", "serve.ops.schema.json"));
const conformanceSuite: ConformanceSuite = JSON.parse(read("contracts", "serve.conformance.cases.json"));
const servedOps = new Set([...contract.ops.always, ...contract.ops.optional]);

function validateRequest(op: string, params: unknown): string[] {
  const spec = contract.operations[op];
  if (!spec) return [`unknown operation "${op}"`];
  const envErrors = validateSchema(
    contract,
    contract.envelopes.request,
    { id: "req-1", op, params },
    { strictObjects: true },
  );
  const paramErrors = validateSchema(contract, spec.params, params, { strictObjects: true });
  return [...envErrors, ...paramErrors];
}

function validateResponse(op: string, result: unknown): string[] {
  const spec = contract.operations[op];
  if (!spec) return [`unknown operation "${op}"`];
  const envErrors = validateSchema(
    contract,
    contract.envelopes.response,
    { id: "req-1", ok: true, result },
    { strictObjects: false },
  );
  const resultErrors = validateSchema(contract, spec.result, result, { strictObjects: false });
  return [...envErrors, ...resultErrors];
}

function findManviRoot(): string | undefined {
  const roots = [
    process.env.GITPULSE_MANVI_ROOT,
    path.resolve(REPO, "..", "Manvi"),
    path.resolve(REPO, "..", "..", "..", "..", "Manvi"),
  ];
  return roots.find((root) => root && existsSync(path.join(root, "contracts", "serve.ops.schema.json")));
}

describe("Manvi serve Draft 2020-12 JSON Schema contract", () => {
  it("declares Draft 2020-12 metadata, protocol v1, wire envelopes, and all error codes", () => {
    expect(contract.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(contract.protocol).toBe(1);
    expect(contract.envelopes.request.$ref).toBe("#/$defs/Request");
    expect(contract.envelopes.response.$ref).toBe("#/$defs/Response");
    expect(contract.envelopes.error.$ref).toBe("#/$defs/Error");
    expect(contract.error_codes.length).toBeGreaterThanOrEqual(21);
    expect(contract.$defs.ErrorCode?.enum).toEqual(contract.error_codes);
    expect(contract.error_codes).toEqual(
      expect.arrayContaining([
        "E_BAD_REQUEST",
        "E_BAD_ROOT",
        "E_INTERNAL",
        "E_TOO_LARGE",
        "E_UNREACHABLE",
        "E_RUN_ENDED",
        "E_TURN_IN_FLIGHT",
      ]),
    );
  });

  it("declares params, result, and error schemas for every always and optional operation", () => {
    expect(contract.ops.always.length).toBe(8);
    expect(contract.ops.optional.length).toBeGreaterThanOrEqual(80);
    for (const op of contract.ops.always) {
      expect(contract.operations[op]?.availability, op).toBe("always");
      expect(contract.operations[op]?.params, `${op} params`).toBeDefined();
      expect(contract.operations[op]?.result, `${op} result`).toBeDefined();
      expect(contract.operations[op]?.errors?.length, `${op} errors`).toBeGreaterThan(0);
    }
    for (const op of contract.ops.optional) {
      expect(contract.operations[op]?.availability, op).toBe("optional");
      expect(contract.operations[op]?.params, `${op} params`).toBeDefined();
      expect(contract.operations[op]?.result, `${op} result`).toBeDefined();
      expect(contract.operations[op]?.errors?.length, `${op} errors`).toBeGreaterThan(0);
    }
  });

  it("matches Manvi's vendored contracts when Manvi is checked out beside GitPulse", () => {
    const manvi = findManviRoot();
    if (!manvi) return;
    expect(read("contracts", "serve.ops.schema.json")).toBe(
      readFileSync(path.join(manvi, "contracts", "serve.ops.schema.json"), "utf8"),
    );
    expect(read("contracts", "serve.conformance.cases.json")).toBe(
      readFileSync(path.join(manvi, "contracts", "serve.conformance.cases.json"), "utf8"),
    );
  });
});

describe("Waylode request and response fixtures conform to the JSON Schema", () => {
  const sampleVerifyRecord = {
    run_id: "verify-1",
    item_id: "task-1",
    request_id: "req-1",
    worktree: "/tmp/repo",
    base: "main",
    head: "HEAD",
    state: "completed",
    outcome: "passed",
    started_at: "2026-01-01T00:00:00Z",
    finished_at: "2026-01-01T00:00:05Z",
    critic_read_only: true,
    critic_summary: "All checks passed.",
    changes: { total: 1, untracked: 0, capped: false, paths: ["src/main.rs"] },
    criteria: [],
    degraded: [],
  };

  const sampleScanView = {
    scan_id: "scan-1",
    repo_root: "/tmp/repo",
    state: "completed",
    started_at: 1700000000,
    max_proposals: 10,
    new_count: 0,
    attached_count: 0,
    over_cap: 0,
    complete: true,
    board_complete: true,
    coverage: [],
    proposals: [],
  };

  const validFixtures: Array<{ op: string; params: Record<string, unknown>; result: Record<string, unknown> }> = [
    {
      op: "hello",
      params: { protocol: 1, host: "waylode" },
      result: {
        protocol: 1,
        ops: ["hello", "policy.check.file", "serve.status"],
        posture: "host",
        managed_providers: ["codex", "claude"],
        op_limits: {
          "work.runs.managed.prepare": { lane: "managed", deadline_ms: 180000 },
        },
        withholds_provider_credentials: true,
        withheld_provider_env: ["ANTHROPIC_API_KEY"],
        capabilities: { socket_listen: true },
      },
    },
    {
      op: "policy.check.file",
      params: {
        root: "/tmp/repo",
        path: "src/main.rs",
        op: "write",
        scope: { task_id: "task-1", allowed_commands: ["cargo test"] },
      },
      result: {
        action: "allow",
        rule: "file.in_root",
        severity: "none",
        target: "src/main.rs",
        reason: "within repository root",
      },
    },
    {
      op: "policy.check.command",
      params: {
        root: "/tmp/repo",
        command: "git status",
        scope: { task_id: "task-1", allowed_commands: ["git status"] },
      },
      result: {
        action: "allow",
        rule: "command.allowed",
        severity: "none",
        target: "git status",
        reason: "allowed by scope",
      },
    },
    {
      op: "capability.probe",
      params: { model: "gpt-4o", assume_model_served: true },
      result: {
        model: "gpt-4o",
        source: "declared",
        describe: "gpt-4o",
        discovered: false,
        capabilities_known: true,
        context_window: 128000,
        max_output_tokens: 16384,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        embedding: false,
      },
    },
    {
      op: "local.scan",
      params: { endpoints: ["http://127.0.0.1:11434"], timeout_ms: 500 },
      result: { servers: [], scanned: 1, capabilities: false },
    },
    {
      op: "chat.prepare",
      params: {
        session_id: "tab-1",
        context_window: 8192,
        messages: [{ role: "user", text: "hello" }],
      },
      result: {
        before_tokens: 10,
        after_tokens: 10,
        threshold_tokens: 6000,
        target_tokens: 4000,
        calibration_ratio: 1,
        calibration_samples: 0,
        insufficient: false,
        steps: [],
      },
    },
    {
      op: "chat.settle",
      params: { content: "Done." },
      result: { text: "Done." },
    },
    {
      op: "chat.forget",
      params: { session_id: "tab-1" },
      result: { forgotten: true },
    },
    {
      op: "serve.status",
      params: {},
      result: {
        protocol: 1,
        owner_id: "owner-1",
        process_id: 4242,
        controller: true,
        idle_exit_ms: 300000,
        jobs: [
          {
            id: "run-1",
            session_id: "sess-1",
            owner_id: "owner-1",
            process_id: 4242,
            activated: true,
            phase: "running",
          },
        ],
      },
    },
    {
      op: "serve.stop_all",
      params: { wait_ms: 10000 },
      result: { stopped: ["run-1"], pending: [] },
    },
    {
      op: "devmap.status",
      params: { root: "/tmp/repo" },
      result: {
        binary_version: "0.1.0",
        db_path: "/tmp/repo/.devmap/index.db",
        edge_count: 10,
        expected_schema_version: 1,
        generation_id: 1,
        host_contract_version: 1,
        is_fresh: true,
        node_count: 5,
        pending_count: 0,
        quarantined_count: 0,
        query_ready: true,
        reader_ready: true,
        schema_relation: "exact",
        schema_version: 1,
      },
    },
    {
      op: "devmap.query",
      params: { root: "/tmp/repo", kind: "search", depth: 1, query: "HelloResult" },
      result: { data: { hits: [] } },
    },
    {
      op: "harness.resolve",
      params: {
        session_id: "tab-1",
        provider: "anthropic",
        spec: {
          kind: "inline",
          inline: { name: "team", sections: [{ name: "rules", order: 70, text: "Be brief." }] },
        },
      },
      result: { sections: [], roles: [], skills: [], digest: "sha256:abc", rejected: [] },
    },
    {
      op: "work.verify.task",
      params: { item_id: "task-1", worktree: "/tmp/repo", base: "main", head: "HEAD", request_id: "req-1" },
      result: { record: sampleVerifyRecord, replayed: false },
    },
    {
      op: "work.verify.get",
      params: { item_id: "task-1" },
      result: { record: sampleVerifyRecord, replayed: false },
    },
    {
      op: "work.runs.managed.prepare",
      params: {
        id: "task-1",
        request_id: "req-1",
        expected_revision: 1,
        max_continuations: 3,
      },
      result: {
        id: "run-1",
        session_id: "sess-1",
        owner_id: "owner-1",
        process_id: 4242,
        protocol_version: 1,
        phase: "awaiting_activation",
      },
    },
    {
      op: "work.runs.managed.continue",
      params: { id: "run-1", request_id: "req-2", message: "keep going" },
      result: {
        state: "running",
        request_id: "req-2",
        turn: 2,
        max_turns: 5,
        idle_deadline: 1700000300,
      },
    },
    {
      op: "work.scan.gaps",
      params: { repo_root: "/tmp/repo", max_proposals: 10 },
      result: sampleScanView,
    },
    {
      op: "work.scan.get",
      params: { scan_id: "scan-1" },
      result: sampleScanView,
    },
    {
      op: "work.enhancements.refine",
      params: { id: "enh-1", request_id: "req-1", expected_revision: 1, repo_root: "/tmp/repo" },
      result: {
        ok: true,
        applied: true,
        dropped: [],
        enhancement_id: "enh-1",
        task_id: "task-1",
        request_id: "req-1",
        source_revision: 1,
        provider: "openai",
        model: "gpt-4o",
        grounding: {
          board: { has_more: false, scanned: 1, total: 1 },
          index_fresh: true,
          status: "ok",
          symbols: [],
        },
        limits: { max_criteria: 5, max_proposals: 3, max_splits: 2 },
        proposal: { acceptance_criteria: [], duplicate_of: [], split_into: [] },
      },
    },
    {
      op: "work.assist.complete",
      params: { system: "You are concise.", user: "Summarize.", max_output_tokens: 256, dry_run: true },
      result: {
        ok: true,
        text: "",
        reasoning: "",
        provider: "openai",
        model: "gpt-4o",
        stop_reason: "dry_run",
        context_window: 128000,
        input_tokens: 10,
        output_tokens: 0,
        max_output_tokens: 256,
        truncated: false,
        redactions: 0,
      },
    },
    {
      op: "work.items.list",
      params: { limit: 25, status: "ready" },
      result: { ok: true, items: [], total: 0, shown: 0, has_more: false, next_cursor: "" },
    },
  ];

  it.each(validFixtures)("validates $op params and result against Draft 2020-12 schema", ({ op, params, result }) => {
    expect(servedOps.has(op)).toBe(true);
    expect(validateRequest(op, params), `${op} params`).toEqual([]);
    expect(validateResponse(op, result), `${op} result`).toEqual([]);
  });

  it("tolerates forward-compatible unknown fields on responses", () => {
    const errors = validateResponse("hello", {
      protocol: 1,
      ops: ["hello"],
      posture: "host",
      withholds_provider_credentials: true,
      withheld_provider_env: ["ANTHROPIC_API_KEY"],
      capabilities: { socket_listen: true, future_flag: true },
      future_top_level_field: { nested: 123 },
    });
    expect(errors).toEqual([]);
  });

  it("rejects undeclared request fields, missing required fields, bad enums, and wrong types", () => {
    // Undeclared field inside HostScope (the original regression this suite prevents)
    expect(
      validateRequest("policy.check.command", {
        root: "/tmp/repo",
        command: "git status",
        scope: { task_id: "t1", undeclared_scope_field: true },
      }).length,
    ).toBeGreaterThan(0);

    // Missing required root/repo_root fields
    expect(validateRequest("devmap.status", {}).length).toBeGreaterThan(0);
    expect(validateRequest("devmap.query", { query: "foo" }).length).toBeGreaterThan(0);
    expect(validateRequest("work.scan.gaps", {}).length).toBeGreaterThan(0);
    expect(validateRequest("work.enhancements.refine", { id: "e1" }).length).toBeGreaterThan(0);

    // Invalid enum value
    expect(
      validateRequest("policy.check.file", { root: "/tmp/repo", path: "a.txt", op: "truncate" }).length,
    ).toBeGreaterThan(0);
    expect(validateRequest("work.items.list", { status: "nonexistent_status" }).length).toBeGreaterThan(0);

    // Wrong field types
    expect(validateRequest("hello", { protocol: "1" }).length).toBeGreaterThan(0);
    expect(
      validateResponse("hello", {
        protocol: 1,
        ops: ["hello"],
        posture: "host",
        withholds_provider_credentials: true,
        withheld_provider_env: [],
        managed_providers: "codex",
      }).length,
    ).toBeGreaterThan(0);

    // Invalid error code
    expect(
      validateSchema(contract, contract.envelopes.error, {
        code: "E_NOT_A_REAL_CODE",
        message: "boom",
      }).length,
    ).toBeGreaterThan(0);
  });

  it("declares profile worker operations as optional rather than always", () => {
    for (const op of [
      "work.verify.task",
      "work.verify.get",
      "work.scan.gaps",
      "work.scan.get",
      "work.scan.cancel",
      "work.enhancements.generate",
      "work.enhancements.refine",
      "work.assist.complete",
      "work.tasks.suggest",
      "work.tasks.organize",
      "work.runs.managed.prepare",
      "work.runs.managed.continue",
    ]) {
      expect(contract.ops.optional).toContain(op);
      expect(contract.ops.always).not.toContain(op);
    }
  });
});

describe("vendored black-box conformance cases", () => {
  it("matches the schema for every positive request in serve.conformance.cases.json", () => {
    expect(conformanceSuite.protocol).toBe(contract.protocol);
    expect(conformanceSuite.cases.length).toBeGreaterThan(0);
    for (const tc of conformanceSuite.cases) {
      if (tc.negative_params || tc.raw_lines || !tc.requests) continue;
      for (const req of tc.requests) {
        const op = String(req.op ?? "");
        if (!contract.operations[op]) continue;
        const errors = validateSchema(contract, contract.operations[op].params, req.params ?? {}, {
          strictObjects: tc.category !== "compatibility",
        });
        expect(errors, `case ${tc.name} op ${op}`).toEqual([]);
      }
    }
  });

  const manviBin = process.env.MANVI_BIN;
  const liveIt = manviBin ? it : it.skip;

  liveIt("passes live manvi version --json capability probe and black-box NDJSON conformance", async () => {
    const versionOut = execFileSync(manviBin!, ["version", "--json"], { encoding: "utf8" });
    const version = JSON.parse(versionOut) as { serve_capabilities?: { socket_listen?: boolean } };
    expect(version.serve_capabilities?.socket_listen).toBe(true);

    const runSession = (lines: string[]): Promise<Array<Record<string, unknown>>> =>
      new Promise((resolve, reject) => {
        const child = spawn(manviBin!, ["serve", "--posture", "host"], {
          stdio: ["pipe", "pipe", "pipe"],
          env: { ...process.env, MANVI_HARNESS_INIT_ENABLED: "false" },
        });
        const responses: Array<Record<string, unknown>> = [];
        const rl = createInterface({ input: child.stdout });
        rl.on("line", (line) => {
          if (line.trim()) responses.push(JSON.parse(line) as Record<string, unknown>);
        });
        child.on("error", reject);
        child.on("close", (code) => {
          if (code !== 0) reject(new Error(`manvi serve exited with code ${code}`));
          else resolve(responses);
        });
        for (const line of lines) child.stdin.write(`${line}\n`);
        child.stdin.end();
      });

    // Probe advertised ops via hello
    const [helloResp] = await runSession([JSON.stringify({ id: "h", op: "hello", params: { protocol: 1 } })]);
    expect(helloResp.ok).toBe(true);
    const advertised = new Set(((helloResp.result as { ops?: string[] })?.ops ?? []) as string[]);

    for (const tc of conformanceSuite.cases) {
      const lines = tc.raw_lines ?? (tc.requests ?? []).map((r) => JSON.stringify(r));
      const resps = await runSession(lines);
      const expected =
        tc.requires_op && !advertised.has(tc.requires_op) && tc.expect_when_absent ? tc.expect_when_absent : tc.expect;
      expect(resps.length, tc.name).toBe(expected.length);
      for (let i = 0; i < expected.length; i++) {
        const exp = expected[i];
        const got = resps[i];
        expect(got.id, `${tc.name}[${i}].id`).toBe(exp.id);
        expect(got.ok, `${tc.name}[${i}].ok`).toBe(exp.ok);
        if (exp.error_code) {
          expect((got.error as { code?: string })?.code, `${tc.name}[${i}].error.code`).toBe(exp.error_code);
        }
        if (exp.ok && exp.result_schema_op) {
          expect(validateResponse(exp.result_schema_op, got.result), `${tc.name}[${i}] schema`).toEqual([]);
        }
        if (exp.result_has_fields) {
          const resObj = (got.result ?? {}) as Record<string, unknown>;
          for (const field of exp.result_has_fields) {
            expect(field in resObj, `${tc.name}[${i}] missing field ${field}`).toBe(true);
          }
        }
        if (exp.result_equals) {
          const resObj = (got.result ?? {}) as Record<string, unknown>;
          for (const [k, v] of Object.entries(exp.result_equals)) {
            expect(resObj[k], `${tc.name}[${i}].result.${k}`).toEqual(v);
          }
        }
      }
    }
  });
});
