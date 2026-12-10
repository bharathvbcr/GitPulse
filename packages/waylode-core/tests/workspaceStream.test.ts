import { describe, expect, test } from "bun:test";
import {
  MAX_WORKSPACE_CHUNK_RAW_BYTES,
  assertCleanSignedWorkspaceTxCommit,
  type SignedWorkspaceTxCommit,
  type WorkspaceInspectionPayload,
  type WorkspaceStreamChunk,
} from "../src/protocol/types";
import {
  WorkspaceStreamAssembler,
  decodeBase64ToBytes,
} from "../src/protocol/workspaceStream";

function encodeBase64(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("base64");
}

function makeFakeSha256(seed: string): string {
  // 64 lowercase hex chars deterministic for unit tests (assembler verifies format & length;
  // full cryptographic SHA-256 verification runs in Rust `waylode-protocol`).
  const hex = Buffer.from(seed, "utf8").toString("hex");
  return hex.padEnd(64, "0").slice(0, 64);
}

function buildChunks(
  payload: WorkspaceInspectionPayload,
  streamId = "ws-stream-1",
  chunkSize = MAX_WORKSPACE_CHUNK_RAW_BYTES,
): WorkspaceStreamChunk[] {
  const raw = new TextEncoder().encode(JSON.stringify(payload));
  const totalChunks = Math.max(1, Math.ceil(raw.byteLength / chunkSize));
  const payloadSha = makeFakeSha256(`payload:${raw.byteLength}:${streamId}`);
  const chunks: WorkspaceStreamChunk[] = [];
  for (let idx = 0; idx < totalChunks; idx += 1) {
    const start = idx * chunkSize;
    const end = Math.min(raw.byteLength, start + chunkSize);
    const slice = raw.subarray(start, end);
    chunks.push({
      stream_id: streamId,
      request_id: "req-core-1",
      session_key: payload.session_key,
      kind: "workspace_bundle",
      chunk_index: idx,
      total_chunks: totalChunks,
      total_bytes: raw.byteLength,
      chunk_sha256: makeFakeSha256(`chunk:${idx}:${slice.byteLength}`),
      payload_sha256: payloadSha,
      data_b64: encodeBase64(slice),
    });
  }
  return chunks;
}

describe("WorkspaceStreamAssembler (waylode-core)", () => {
  test("reassembles >96 KiB unified diff + blast_radius across multiple chunks", () => {
    const bigDiffLine = "+const line = 'workspace-stream-chunk-payload-verification';\n";
    const unifiedDiff = `@@ -1,2 +1,1800 @@\n${bigDiffLine.repeat(1800)}`;
    const payload: WorkspaceInspectionPayload = {
      session_key: "claude:repo-1",
      repo_path: "/work/repo-1",
      branch: "main",
      dirty_files: 1,
      generated_at_ms: 1_750_000_000_000,
      diff_files: [
        {
          path: "src/broker/transaction.ts",
          additions: 1800,
          deletions: 2,
          unified_diff: unifiedDiff,
        },
      ],
      blast_radius: {
        target_symbol: "WorkspaceTransactionBroker::execute",
        impacted_files: ["src/broker/transaction.ts", "src/broker/rollback.ts"],
        direct_callers: 5,
        affected_tests: ["tests/broker.test.ts"],
        unattributed_count: 0,
        walk_incomplete: false,
        truncated: false,
      },
    };

    const chunks = buildChunks(payload);
    expect(chunks.length).toBeGreaterThanOrEqual(3);

    const assembler = new WorkspaceStreamAssembler(chunks[0]);
    expect(assembler.isComplete()).toBe(false);
    expect(assembler.highestContiguousChunk()).toBe(0);

    for (let i = 1; i < chunks.length; i += 1) {
      assembler.pushChunk(chunks[i]);
    }
    expect(assembler.isComplete()).toBe(true);
    expect(assembler.highestContiguousChunk()).toBe(chunks.length - 1);

    const progress = assembler.getProgress();
    expect(progress.complete).toBe(true);
    expect(progress.received_chunks).toBe(chunks.length);
    expect(progress.received_bytes).toBeGreaterThan(65_500);

    const decoded = assembler.finishPayload();
    expect(decoded.session_key).toBe("claude:repo-1");
    expect(decoded.diff_files[0].path).toBe("src/broker/transaction.ts");
    expect(decoded.diff_files[0].unified_diff).toBe(unifiedDiff);
    expect(decoded.blast_radius?.target_symbol).toBe("WorkspaceTransactionBroker::execute");
  });

  test("tracks contiguous resume cursor when chunks arrive out of order", () => {
    const payload: WorkspaceInspectionPayload = {
      session_key: "codex:repo-2",
      repo_path: "/work/repo-2",
      dirty_files: 1,
      generated_at_ms: 1_750_000_000_123,
      diff_files: [
        {
          path: "src/app.ts",
          additions: 400,
          deletions: 10,
          unified_diff: "+const a = 1234567890;\n".repeat(400),
        },
      ],
    };
    const chunks = buildChunks(payload, "ws-ooo", 2048);
    expect(chunks.length).toBeGreaterThanOrEqual(4);

    const assembler = new WorkspaceStreamAssembler(chunks[0]);
    assembler.pushChunk(chunks[2]);
    // Chunk 1 is missing so contiguous cursor stays at 0
    expect(assembler.highestContiguousChunk()).toBe(0);

    assembler.pushChunk(chunks[1]);
    expect(assembler.highestContiguousChunk()).toBe(2);

    for (let i = 3; i < chunks.length; i += 1) {
      assembler.pushChunk(chunks[i]);
    }
    expect(assembler.isComplete()).toBe(true);
    expect(assembler.finishPayload().session_key).toBe("codex:repo-2");
  });

  test("rejects duplicate chunk replay", () => {
    const payload: WorkspaceInspectionPayload = {
      session_key: "claude:replay",
      repo_path: "/work/replay",
      dirty_files: 0,
      generated_at_ms: 1_750_000_000_000,
      diff_files: [],
    };
    const chunks = buildChunks(payload, "ws-replay");
    const assembler = new WorkspaceStreamAssembler(chunks[0]);
    expect(() => assembler.pushChunk(chunks[0])).toThrow(/Replay detected/i);
  });

  test("decodes base64 cleanly", () => {
    const bytes = decodeBase64ToBytes(encodeBase64(new TextEncoder().encode("hello workspace")));
    expect(new TextDecoder().decode(bytes)).toBe("hello workspace");
  });
});

describe("assertCleanSignedWorkspaceTxCommit (waylode-core)", () => {
  const validCommit: SignedWorkspaceTxCommit = {
    host_id: "host-desktop-1",
    tx_id: "tx-abc-123",
    session_key: "claude:repo-1",
    plan_sha256: "a".repeat(64),
    nonce: "nonce-unique-001",
    issued_at: 1_750_000_000,
    expires_at: 1_750_000_300,
    device_id: "mobile-iphone-1",
    sig_p256_der_b64: "MEUCIQDfakeSigBytes==",
  };

  test("accepts valid SignedWorkspaceTxCommit", () => {
    expect(() => assertCleanSignedWorkspaceTxCommit(validCommit)).not.toThrow();
  });

  test("rejects unknown fields (deny_unknown_fields parity)", () => {
    const tampered = { ...validCommit, override_steps: ["rm -rf /"] };
    expect(() => assertCleanSignedWorkspaceTxCommit(tampered)).toThrow(/Forbidden field/i);
  });

  test("rejects malformed plan_sha256", () => {
    const badHash = { ...validCommit, plan_sha256: "not-a-sha256" };
    expect(() => assertCleanSignedWorkspaceTxCommit(badHash)).toThrow(/plan_sha256/i);
  });

  test("rejects non-increasing expires_at", () => {
    const badWindow = { ...validCommit, expires_at: validCommit.issued_at };
    expect(() => assertCleanSignedWorkspaceTxCommit(badWindow)).toThrow(/expires_at/i);
  });
});
