import { afterEach, describe, expect, it } from "vitest";
import {
  WaylodeCrypto,
  __setWaylodeCryptoBindingForTests,
  type NativeWaylodeCryptoBinding,
} from "@waylode/crypto";
import {
  ControlPlaneClient,
  type ControlPlaneTransport,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import type {
  ProbeGap,
  SessionSnapshot,
  SignedAgentLifecycle,
  SignedGitActionConfirm,
} from "../src/protocol/types";
import { filterInboxSessions, formatDirtyFilesLabel } from "../src/state/inboxFilters";
import { deriveLifecycleActionStates } from "../src/state/lifecycleCapabilities";

class FakeEncryptedSocket implements EncryptedTunnelSocket {
  readonly sent: Record<string, unknown>[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onclose: ((event: { code: number; reason?: string }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;

  sendEncryptedEvent(payload: Record<string, unknown>): void {
    this.sent.push(payload);
  }
  close(): void {}
  emitOpen(): void {
    this.onopen?.();
  }
  emitMessage(payload: Record<string, unknown>): void {
    this.onmessage?.({ data: JSON.stringify(payload) });
  }
}

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    session_key: "sess-1",
    host_id: "host-1",
    repo_path: "/repos/alpha",
    repo_label: "alpha",
    worktree_path: "/repos/alpha",
    branch: "main",
    harness: "claude",
    title: "Claude Session",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      supports_interrupt: true,
      supports_stop: true,
      supports_pause: false,
      supports_resume: false,
      supports_git_actions: true,
      ungated: false,
      pty_input_enabled: false,
    },
    active_subagents: [],
    pending_approval_ids: [],
    dirty_files: 2,
    updated_at_ms: 1_800_000_000_000,
    ...overrides,
  };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("UnifiedInboxScreen gap filtering and dirty_files display", () => {
  it("filters 'gaps' accurately for ProbeGap repo/worktree matches and unobserved sub-agents", () => {
    const gapMatchedRepo = makeSession({
      session_key: "s-gap-repo",
      repo_path: "/repos/broken",
      worktree_path: "/repos/broken",
    });
    const gapMatchedWorktree = makeSession({
      session_key: "s-gap-wt",
      repo_path: "/repos/main",
      worktree_path: "/repos/main-wt-gap",
    });
    const unobservedSubagent = makeSession({
      session_key: "s-unobserved-sub",
      repo_path: "/repos/clean",
      worktree_path: "/repos/clean",
      active_subagents: [
        {
          agent_id: "sub-1",
          parent_session_id: "s-unobserved-sub",
          kind: "worker",
          status: "working",
          attention_observed: false,
          started_at_ms: 1000,
          updated_at_ms: 2000,
        },
      ],
    });
    const healthySession = makeSession({
      session_key: "s-healthy",
      repo_path: "/repos/healthy",
      worktree_path: "/repos/healthy",
      active_subagents: [
        {
          agent_id: "sub-ok",
          parent_session_id: "s-healthy",
          kind: "worker",
          status: "working",
          attention_observed: true,
          started_at_ms: 1000,
          updated_at_ms: 2000,
        },
      ],
    });

    const gaps: ProbeGap[] = [
      {
        id: "gap-1",
        repo_path: "/repos/broken",
        label: "broken",
        kind: "failed",
        reason: "git status failed",
      },
      {
        id: "gap-2",
        repo_path: "/repos/main-wt-gap",
        label: "main-wt-gap",
        kind: "stale",
        reason: "stale telemetry",
      },
    ];

    const filtered = filterInboxSessions(
      [gapMatchedRepo, gapMatchedWorktree, unobservedSubagent, healthySession],
      gaps,
      "gaps",
    );
    expect(filtered.map((s) => s.session_key)).toEqual([
      "s-gap-repo",
      "s-gap-wt",
      "s-unobserved-sub",
    ]);
  });

  it("formats measured dirty_files honestly and returns null when unmeasured", () => {
    expect(formatDirtyFilesLabel(undefined)).toBeNull();
    expect(formatDirtyFilesLabel(0)).toBe("clean");
    expect(formatDirtyFilesLabel(1)).toBe("1 dirty file");
    expect(formatDirtyFilesLabel(4)).toBe("4 dirty files");
  });
});

describe("Capability-gated agent lifecycle controls", () => {
  it("disables unsupported actions with clear reasons", () => {
    const session = makeSession({
      harness: "antigravity",
      presence: "paused",
      capabilities: {
        harness: "antigravity",
        approval_channel: "native_only",
        supports_remote_approval: false,
        supports_active_steering: true,
        supports_idle_wake: false,
        supports_interrupt: false,
        supports_stop: false,
        supports_pause: true,
        supports_resume: true,
        supports_git_actions: true,
        ungated: true,
        pty_input_enabled: false,
      },
    });

    const states = deriveLifecycleActionStates(session);
    const byAction = Object.fromEntries(states.map((s) => [s.action, s]));
    expect(byAction.interrupt.enabled).toBe(false);
    expect(byAction.interrupt.disabledReason).toContain("native_only");
    expect(byAction.stop.enabled).toBe(false);
    expect(byAction.stop.disabledReason).toContain("cannot be stopped remotely");
    expect(byAction.pause.enabled).toBe(false);
    expect(byAction.pause.disabledReason).toBe("Session is already paused.");
    expect(byAction.resume.enabled).toBe(true);
    expect(byAction.resume.disabledReason).toBeUndefined();
  });
});

describe("Mobile ControlPlaneClient on-demand RPCs and signed actions", () => {
  function setupClient() {
    const socket = new FakeEncryptedSocket();
    const transport: ControlPlaneTransport = {
      protocol: "noise_ik_gptf_v1",
      connectEncrypted: () => socket,
    };
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "mob-1",
      transport,
    });
    client.connect();
    socket.emitOpen();
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 1,
      seq: 1,
      sessions: [makeSession()],
      open_approvals: [],
      generated_at_ms: 1_800_000_000_000,
    });
    return { client, socket };
  }

  it("correlates paginated workspace_diff_req and blast_radius_req over the encrypted tunnel", async () => {
    const { client, socket } = setupClient();

    const diffPromise = client.requestWorkspaceDiff({
      request_id: "diff-1",
      session_key: "sess-1",
      max_files: 1,
      max_bytes: 16_384,
    });
    expect(socket.sent.at(-1)).toMatchObject({
      type: "workspace_diff_req",
      req: { request_id: "diff-1", session_key: "sess-1" },
    });
    socket.emitMessage({
      type: "workspace_diff_resp",
      resp: {
        request_id: "diff-1",
        session_key: "sess-1",
        files: [
          {
            path: "src/app.ts",
            status: "M",
            additions: 3,
            deletions: 1,
            hunk: "@@ -1 +1 @@\n-old\n+new\n",
            truncated: false,
            binary: false,
          },
        ],
        total_files: 2,
        next_cursor: "1",
        truncated: true,
        truncation_reason: "1 more file available",
      },
    });
    const diffResp = await diffPromise;
    expect(diffResp.files).toHaveLength(1);
    expect(diffResp.next_cursor).toBe("1");
    expect(diffResp.truncated).toBe(true);

    const blastPromise = client.requestBlastRadius({
      request_id: "br-1",
      session_key: "sess-1",
    });
    socket.emitMessage({
      type: "blast_radius_resp",
      resp: {
        request_id: "br-1",
        session_key: "sess-1",
        available: true,
        summary: {
          target_files: ["src/app.ts"],
          impacted_files: ["src/index.ts"],
          impacted_count: 1,
          high_risk_files: [],
          summary_text: "1 file impacted",
        },
      },
    });
    const blastResp = await blastPromise;
    expect(blastResp.available).toBe(true);
    expect(blastResp.summary?.impacted_count).toBe(1);
  });

  it("enforces hardware P-256 signature validation and updates session state for lifecycle & Git actions", async () => {
    const { client, socket } = setupClient();

    const validLifecycleSig: SignedAgentLifecycle = {
      host_id: "host-1",
      session_key: "sess-1",
      request_id: "lc-1",
      action: "interrupt",
      issued_at: 1000,
      expires_at: 1120,
      nonce: "nonce-lc-1",
      device_id: "mob-1",
      sig_p256_der_b64: "MEUCIQ==",
    };

    // Envelope mismatch must fail closed before transmitting.
    await expect(
      client.sendAgentLifecycle({
        request_id: "lc-1",
        session_key: "sess-1",
        action: "stop",
        signed: validLifecycleSig,
      }),
    ).rejects.toThrow(/SECURITY VIOLATION/);

    // Valid signed lifecycle action sends and updates session presence on applied response.
    const lcPromise = client.sendAgentLifecycle({
      request_id: "lc-1",
      session_key: "sess-1",
      action: "interrupt",
      signed: validLifecycleSig,
    });
    socket.emitMessage({
      type: "agent_lifecycle_resp",
      resp: {
        request_id: "lc-1",
        session_key: "sess-1",
        action: "interrupt",
        status: "applied",
        presence: "idle",
      },
    });
    const lcResp = await lcPromise;
    expect(lcResp.status).toBe("applied");
    expect(client.getState().sessions[0].presence).toBe("idle");

    // Two-step Git action preview -> confirm updates branch & dirty_files.
    const previewPromise = client.previewGitAction({
      request_id: "git-1",
      session_key: "sess-1",
      action: "branch_create",
      branch_name: "feat/signed-git",
    });
    socket.emitMessage({
      type: "git_action_preview_resp",
      resp: {
        request_id: "git-1",
        session_key: "sess-1",
        action: "branch_create",
        allowed: true,
        confirm_token: "tok-git-1",
        params_sha256: "e".repeat(64),
        current_branch: "main",
        dirty_files: 2,
        affected_files: ["src/app.ts"],
      },
    });
    const preview = await previewPromise;
    expect(preview.allowed).toBe(true);

    const validGitSig: SignedGitActionConfirm = {
      host_id: "host-1",
      session_key: "sess-1",
      request_id: "git-1",
      action: "branch_create",
      params_sha256: "e".repeat(64),
      issued_at: 1000,
      expires_at: 1120,
      nonce: "nonce-git-1",
      device_id: "mob-1",
      sig_p256_der_b64: "MEUCIQ==",
    };

    // Unknown field on SignedGitActionConfirm must fail closed.
    await expect(
      client.confirmGitAction({
        request_id: "git-1",
        session_key: "sess-1",
        action: "branch_create",
        branch_name: "feat/signed-git",
        confirm_token: preview.confirm_token,
        signed: { ...validGitSig, extra: "injected" } as unknown as SignedGitActionConfirm,
      }),
    ).rejects.toThrow(/Unknown field/);

    const confirmPromise = client.confirmGitAction({
      request_id: "git-1",
      session_key: "sess-1",
      action: "branch_create",
      branch_name: "feat/signed-git",
      confirm_token: preview.confirm_token,
      signed: validGitSig,
    });
    socket.emitMessage({
      type: "git_action_confirm_resp",
      resp: {
        request_id: "git-1",
        session_key: "sess-1",
        action: "branch_create",
        status: "applied",
        branch: "feat/signed-git",
        dirty_files: 0,
      },
    });
    const confirmResp = await confirmPromise;
    expect(confirmResp.status).toBe("applied");
    expect(client.getState().sessions[0].branch).toBe("feat/signed-git");
    expect(client.getState().sessions[0].dirty_files).toBe(0);
  });

  it("fails closed in WaylodeCrypto native signing sheets when native sheet is missing or metadata mismatches", async () => {
    const partialBinding = {} as unknown as NativeWaylodeCryptoBinding;
    __setWaylodeCryptoBindingForTests(partialBinding);

    const missingLifecycle = await WaylodeCrypto.presentLifecycleConfirmSheet({
      host_id: "host-1",
      session_key: "sess-1",
      request_id: "lc-missing",
      action: "stop",
      repo_label: "alpha",
      harness_label: "claude",
    });
    expect(missingLifecycle.status).toBe("error");

    const badHashGit = await WaylodeCrypto.presentGitActionConfirmSheet({
      host_id: "host-1",
      session_key: "sess-1",
      request_id: "git-bad",
      action: "stash_save",
      params_sha256: "not-hex",
      repo_label: "alpha",
      dirty_files: 1,
    });
    expect(badHashGit.status).toBe("error");

    // Native binding returning tampered params_sha256 must throw SECURITY VIOLATION.
    __setWaylodeCryptoBindingForTests({
      ...partialBinding,
      presentGitActionConfirmSheet: async () => ({
        status: "signed",
        signed_confirm: {
          host_id: "host-1",
          session_key: "sess-1",
          request_id: "git-2",
          action: "stash_save",
          params_sha256: "f".repeat(64),
          issued_at: 1000,
          expires_at: 1120,
          nonce: "n-1",
          device_id: "mob-1",
          sig_p256_der_b64: "MEUCIQ==",
        },
      }),
    });

    await expect(
      WaylodeCrypto.presentGitActionConfirmSheet({
        host_id: "host-1",
        session_key: "sess-1",
        request_id: "git-2",
        action: "stash_save",
        params_sha256: "a".repeat(64),
        repo_label: "alpha",
        dirty_files: 1,
      }),
    ).rejects.toThrow(/SECURITY VIOLATION/);
  });
});
