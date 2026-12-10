import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type ControlPlaneTransport,
  type EncryptedTunnelSocket,
} from "@/client/ControlPlaneClient";
import {
  filterInboxSessions,
  formatDirtyFilesBadge,
} from "@/inbox/filterSessions";
import {
  MAX_WORKSPACE_CHUNK_RAW_BYTES,
  assertCleanSignedWorkspaceTxCommit,
  type ProbeGap,
  type SessionSnapshot,
  type SignedWorkspaceTxCommit,
  type WorkspaceInspectionPayload,
  type WorkspaceStreamChunk,
  type WorkspaceTxPlan,
  type WorkspaceTxResult,
} from "@/protocol/types";

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    session_key: "claude:repo-a",
    host_id: "host-desktop-1",
    repo_path: "/work/repo-a",
    repo_label: "repo-a",
    worktree_path: "/work/repo-a",
    branch: "feat/tx-broker",
    harness: "claude",
    title: "Implement broker",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      ungated: false,
      pty_input_enabled: false,
    },
    active_subagents: [],
    pending_approval_ids: [],
    dirty_files: 0,
    updated_at_ms: 1_750_000_000_000,
    ...overrides,
  };
}

function createFakeTransport(): {
  transport: ControlPlaneTransport;
  sent: Record<string, unknown>[];
  openSocket: () => void;
} {
  const sent: Record<string, unknown>[] = [];
  let socket: EncryptedTunnelSocket | null = null;
  const transport: ControlPlaneTransport = {
    protocol: "noise_ik_gptf_v1",
    connectEncrypted: () => {
      socket = {
        sendEncryptedEvent: (payload) => {
          sent.push(payload);
        },
        close: () => {},
        onopen: null,
        onmessage: null,
        onclose: null,
        onerror: null,
      };
      return socket;
    },
  };
  return {
    transport,
    sent,
    openSocket: () => socket?.onopen?.(),
  };
}

function makeFakeSha256(seed: string): string {
  return Buffer.from(seed, "utf8").toString("hex").padEnd(64, "0").slice(0, 64);
}

function makeChunks(
  payload: WorkspaceInspectionPayload,
  streamId = "ws-mobile-1",
): WorkspaceStreamChunk[] {
  const raw = new TextEncoder().encode(JSON.stringify(payload));
  const totalChunks = Math.max(1, Math.ceil(raw.byteLength / MAX_WORKSPACE_CHUNK_RAW_BYTES));
  const payloadSha = makeFakeSha256(`payload:${streamId}:${raw.byteLength}`);
  const chunks: WorkspaceStreamChunk[] = [];
  for (let idx = 0; idx < totalChunks; idx += 1) {
    const start = idx * MAX_WORKSPACE_CHUNK_RAW_BYTES;
    const end = Math.min(raw.byteLength, start + MAX_WORKSPACE_CHUNK_RAW_BYTES);
    const slice = raw.subarray(start, end);
    chunks.push({
      stream_id: streamId,
      request_id: "req-ws-1",
      session_key: payload.session_key,
      kind: "workspace_bundle",
      chunk_index: idx,
      total_chunks: totalChunks,
      total_bytes: raw.byteLength,
      chunk_sha256: makeFakeSha256(`chunk:${idx}:${slice.byteLength}`),
      payload_sha256: payloadSha,
      data_b64: Buffer.from(slice).toString("base64"),
    });
  }
  return chunks;
}

describe("Inbox gaps filter & dirty_files formatting", () => {
  const cleanSession = makeSession({
    session_key: "claude:clean",
    repo_path: "/work/clean",
    dirty_files: 0,
    active_subagents: [
      {
        agent_id: "sub-1",
        parent_session_id: "claude:clean",
        kind: "reviewer",
        status: "working",
        started_at_ms: 1000,
        updated_at_ms: 2000,
        attention_observed: true,
      },
    ],
  });

  const probeGapSession = makeSession({
    session_key: "codex:gapped",
    repo_path: "/work/gapped",
    harness: "codex",
    dirty_files: 2,
  });

  const unmeasuredDirtySession = makeSession({
    session_key: "manvi:unmeasured",
    repo_path: "/work/unmeasured",
    harness: "manvi",
    dirty_files: undefined,
  });

  const unobservedSubagentSession = makeSession({
    session_key: "claude:unobserved-sub",
    repo_path: "/work/sub",
    dirty_files: 1,
    active_subagents: [
      {
        agent_id: "sub-2",
        parent_session_id: "claude:unobserved-sub",
        kind: "worker",
        status: "working",
        started_at_ms: 1000,
        updated_at_ms: 2000,
        attention_observed: false,
      },
    ],
  });

  const probeGaps: ProbeGap[] = [
    {
      id: "gap-1",
      repo_path: "/work/gapped",
      label: "git status",
      kind: "stale",
      reason: "git index lock held",
    },
  ];

  it('filters "gaps" strictly to sessions with a ProbeGap, unmeasured dirty_files, or attention_observed === false', () => {
    const all = [
      cleanSession,
      probeGapSession,
      unmeasuredDirtySession,
      unobservedSubagentSession,
    ];
    const filtered = filterInboxSessions(all, probeGaps, "gaps");
    expect(filtered.map((s) => s.session_key)).toEqual([
      "codex:gapped",
      "manvi:unmeasured",
      "claude:unobserved-sub",
    ]);
  });

  it("formats dirty_files badges honestly for clean, dirty, and unmeasured states", () => {
    expect(formatDirtyFilesBadge(0)).toEqual({ label: "Clean tree", tone: "clean" });
    expect(formatDirtyFilesBadge(1)).toEqual({ label: "1 dirty file", tone: "dirty" });
    expect(formatDirtyFilesBadge(7)).toEqual({ label: "7 dirty files", tone: "dirty" });
    expect(formatDirtyFilesBadge(undefined)).toEqual({
      label: "Dirty: unmeasured",
      tone: "unmeasured",
    });
  });
});

describe("ControlPlaneClient chunked FrameClass::Workspace streaming & transaction broker", () => {
  it("streams >64 KiB unified diff + blast_radius across multiple chunks, emits ACKs, and hydrates session", () => {
    const { transport, sent, openSocket } = createFakeTransport();
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "mobile-iphone-1",
      transport,
    });
    client.connect();
    openSocket();

    const session = makeSession({ session_key: "claude:big-diff" });
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [session],
      open_tickets: [],
      probe_gaps: [],
    });

    const largeDiff = `@@ -1,2 +1,1600 @@\n${"+const brokerLine = 'chunked-workspace-diff-payload';\n".repeat(1600)}`;
    const chunks = makeChunks({
      session_key: "claude:big-diff",
      repo_path: "/work/repo-a",
      branch: "feat/tx-broker",
      dirty_files: 1,
      generated_at_ms: 1_750_000_000_500,
      diff_files: [
        {
          path: "src-tauri/src/remote/workspace_broker.rs",
          additions: 1600,
          deletions: 2,
          unified_diff: largeDiff,
        },
      ],
      blast_radius: {
        target_symbol: "WorkspaceTransactionBroker::commit",
        impacted_files: ["src-tauri/src/remote/workspace_broker.rs"],
        direct_callers: 3,
        affected_tests: ["workspace_stream_and_tx_tests"],
        unattributed_count: 0,
        walk_incomplete: false,
        truncated: false,
      },
    });
    expect(chunks.length).toBeGreaterThanOrEqual(3);

    for (const chunk of chunks) {
      client.applyEvent({ type: "workspace_stream_chunk", chunk });
    }

    const ackEvents = sent.filter((m) => m.type === "workspace_stream_ack");
    expect(ackEvents.length).toBe(chunks.length);

    const hydrated = client
      .getState()
      .sessions.find((s) => s.session_key === "claude:big-diff");
    expect(hydrated?.diff_files?.[0].path).toBe("src-tauri/src/remote/workspace_broker.rs");
    expect(hydrated?.diff_files?.[0].unified_diff).toBe(largeDiff);
    expect(hydrated?.blast_radius?.target_symbol).toBe("WorkspaceTransactionBroker::commit");
    expect(client.getState().workspaceStreams["claude:big-diff"]?.complete).toBe(true);
  });

  it("tracks workspace tx plan, live step receipts, rollback banner, and manual recovery banner", () => {
    const { transport, sent, openSocket } = createFakeTransport();
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "mobile-iphone-1",
      transport,
    });
    client.connect();
    openSocket();

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeSession({ session_key: "claude:tx-repo", dirty_files: 3 })],
      open_tickets: [],
      probe_gaps: [],
    });

    const plan: WorkspaceTxPlan = {
      tx_id: "tx-1",
      request_id: "req-1",
      host_id: "host-desktop-1",
      session_key: "claude:tx-repo",
      repo_path: "/work/repo-a",
      worktree_path: "/work/repo-a",
      recipe: "safe_stop_and_stash",
      pre_branch: "feat/tx-broker",
      pre_head_oid: "abc123",
      pre_dirty_files: 3,
      steps: [
        {
          step_index: 0,
          kind: "agent_stop",
          label: "Stop active agent",
          command_preview: "runner.stop(claude:tx-repo)",
          rollback_hint: "Restart agent if subsequent step fails",
        },
        {
          step_index: 1,
          kind: "git_stash_save",
          label: "Stash dirty changes",
          command_preview: "git stash push -u -m 'waylode'",
          rollback_hint: "git stash pop",
        },
      ],
      plan_sha256: "b".repeat(64),
      created_at: 1_750_000_000,
      expires_at: 1_750_000_300,
    };

    client.applyEvent({ type: "workspace_tx_plan_resp", plan });
    expect(client.getState().workspacePlans["claude:tx-repo"]?.plan_sha256).toBe("b".repeat(64));

    const commit: SignedWorkspaceTxCommit = {
      host_id: "host-desktop-1",
      tx_id: "tx-1",
      session_key: "claude:tx-repo",
      plan_sha256: "b".repeat(64),
      nonce: "nonce-1",
      issued_at: 1_750_000_005,
      expires_at: 1_750_000_300,
      device_id: "mobile-iphone-1",
      sig_p256_der_b64: "MEUCIQDFakeDerSignature==",
    };
    assertCleanSignedWorkspaceTxCommit(commit);
    client.commitWorkspaceTx(commit);
    expect(sent.some((m) => m.type === "workspace_tx_commit_req")).toBe(true);

    // Reject unknown fields on SignedWorkspaceTxCommit
    expect(() =>
      client.commitWorkspaceTx({
        ...commit,
        extra_step: "rm -rf /",
      } as unknown as SignedWorkspaceTxCommit),
    ).toThrow(/Forbidden field/i);

    client.applyEvent({
      type: "workspace_tx_step_receipt",
      receipt: {
        tx_id: "tx-1",
        session_key: "claude:tx-repo",
        step_index: 0,
        kind: "agent_stop",
        status: "succeeded",
        summary: "Stopped host agent",
        recorded_at_ms: 1_750_000_006_000,
      },
    });
    expect(client.getState().workspaceReceipts["claude:tx-repo"]?.length).toBe(1);

    const rolledBackResult: WorkspaceTxResult = {
      tx_id: "tx-1",
      request_id: "req-1",
      session_key: "claude:tx-repo",
      outcome: "rolled_back",
      failed_step_index: 1,
      failure_reason: "stash failed: index.lock exists",
      rollback_summary: "Restarted agent after stash failure",
      step_receipts: client.getState().workspaceReceipts["claude:tx-repo"] ?? [],
      post_branch: "feat/tx-broker",
      post_dirty_files: 3,
      completed_at_ms: 1_750_000_007_000,
    };
    client.applyEvent({ type: "workspace_tx_result", result: rolledBackResult });
    expect(client.getState().banners[0]?.kind).toBe("tx_rollback");

    const manualRecoveryResult: WorkspaceTxResult = {
      ...rolledBackResult,
      tx_id: "tx-2",
      outcome: "manual_recovery_required",
      manual_recovery_instructions: "Run `git checkout feat/tx-broker && git stash pop` on host.",
    };
    client.applyEvent({ type: "workspace_tx_result", result: manualRecoveryResult });
    expect(client.getState().banners[0]?.kind).toBe("tx_manual_recovery");
    expect(client.getState().banners[0]?.severity).toBe("error");
  });
});
