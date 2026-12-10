import { describe, expect, it } from "vitest";
import { computeWordDiff, parseUnifiedDiffToFlatLines } from "../src/diff/mobileDiff";
import { assertSecureRelayUrl } from "../src/client/noiseRelayTransport";
import {
  deriveCapabilityBadges,
  filterInboxSessions,
  getSessionDirtyFileCount,
  parsePairingQrPayload,
  type ProbeGap,
  type SessionSnapshot,
} from "../src/protocol/types";

function makeSession(overrides: Partial<SessionSnapshot>): SessionSnapshot {
  return {
    session_key: "sess-default",
    repo_path: "/repo",
    repo_label: "Waylode",
    worktree_path: "/repo",
    branch: "main",
    harness: "claude",
    title: "Session",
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
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

describe("Honest capability badges across harnesses", () => {
  it("labels Claude as Universal Presence-Gated", () => {
    const badges = deriveCapabilityBadges(makeSession({}));
    expect(badges.map((b) => b.label)).toEqual(["Universal Presence-Gated"]);
  });

  it("labels Antigravity honestly as Ungated / Native Only + Queued — Next Turn", () => {
    const badges = deriveCapabilityBadges(
      makeSession({
        harness: "antigravity",
        capabilities: {
          harness: "antigravity",
          approval_channel: "native_only",
          supports_remote_approval: false,
          supports_active_steering: true,
          supports_idle_wake: false,
          ungated: true,
          queued_steering_ttl_sec: 7200,
          pty_input_enabled: false,
        },
      }),
    );
    expect(badges.map((b) => b.label)).toEqual([
      "Ungated / Native Only",
      "Queued — Next Turn",
    ]);
  });

  it("labels Codex Tier 1 as Codex App-Server and Manvi as Manvi Policy Authority", () => {
    const codexBadges = deriveCapabilityBadges(
      makeSession({
        harness: "codex",
        capabilities: {
          harness: "codex",
          approval_channel: "codex_app_server",
          supports_remote_approval: true,
          supports_active_steering: true,
          supports_idle_wake: true,
          ungated: false,
          pty_input_enabled: false,
        },
      }),
    );
    expect(codexBadges.map((b) => b.label)).toEqual(["Codex App-Server"]);

    const manviBadges = deriveCapabilityBadges(
      makeSession({
        harness: "manvi",
        capabilities: {
          harness: "manvi",
          approval_channel: "manvi_policy",
          supports_remote_approval: true,
          supports_active_steering: true,
          supports_idle_wake: true,
          ungated: false,
          pty_input_enabled: false,
        },
      }),
    );
    expect(manviBadges.map((b) => b.label)).toEqual(["Manvi Policy Authority"]);
  });
});

describe("Flat-span mobile diff model & QR pairing parser", () => {
  it("computes intra-line word diff segments and hunk line numbers", () => {
    const intra = computeWordDiff("const mode = 'testing';", "const mode = 'enforced';");
    expect(intra.original_segments.some((s) => s.kind === "Removed" && s.text === "testing")).toBe(
      true,
    );
    expect(intra.modified_segments.some((s) => s.kind === "Added" && s.text === "enforced")).toBe(
      true,
    );

    const lines = parseUnifiedDiffToFlatLines(
      "main.go",
      [
        "@@ -118,3 +118,3 @@",
        " func main() {",
        "-  paywall := \"testing\"",
        "+  paywall := \"enforced\"",
        " }",
      ].join("\n"),
    );

    expect(lines[0]?.type).toBe("hdr");
    expect(lines[2]?.type).toBe("del");
    expect(lines[2]?.oldNo).toBe(119);
    expect(lines[2]?.segments?.some((s) => s.kind === "Removed")).toBe(true);
    expect(lines[3]?.type).toBe("add");
    expect(lines[3]?.newNo).toBe(119);
    expect(lines[3]?.segments?.some((s) => s.kind === "Added")).toBe(true);
  });

  describe("parsePairingQrPayload hardening", () => {
    const NOW = 1_800_000_000_000;
    const good = {
      v: 1,
      host_id: "mac-1",
      relay_url: "wss://relay.example.dev/v1/tunnel/ws",
      host_x25519_pub_b64: Buffer.alloc(32, 7).toString("base64"),
      pairing_token: Buffer.alloc(16, 9).toString("base64url"),
      safety_code: "482-910",
      expires_at_ms: NOW + 5 * 60_000,
    };
    const parse = (over: Record<string, unknown>) =>
      parsePairingQrPayload(JSON.stringify({ ...good, ...over }), NOW);

    it("accepts a well-formed payload", () => {
      expect(parse({}).safety_code).toBe("482-910");
    });

    it.each([
      ["ws scheme", { relay_url: "ws://relay.example.dev/x" }, /relay_url/],
      ["https scheme", { relay_url: "https://relay.example.dev/x" }, /relay_url/],
      ["userinfo", { relay_url: "wss://u:p@relay.example.dev/x" }, /credentials/],
      ["unparseable relay", { relay_url: "not a url" }, /relay_url/],
      ["expired", { expires_at_ms: NOW - 1 }, /expired/],
      ["too far in future", { expires_at_ms: NOW + 10 * 60_000 + 1 }, /10 minutes/],
      ["non-integer expiry", { expires_at_ms: NOW + 1000.5 }, /integer/],
      ["short token", { pairing_token: "abc123" }, /pairing_token/],
      ["non-base64url token", { pairing_token: "a".repeat(21) + "+" }, /pairing_token/],
      ["oversized token", { pairing_token: "a".repeat(129) }, /pairing_token/],
      ["16-byte host key", { host_x25519_pub_b64: Buffer.alloc(16).toString("base64") }, /32 bytes/],
      ["33-byte host key", { host_x25519_pub_b64: Buffer.alloc(33).toString("base64") }, /32 bytes/],
      ["bad safety code", { safety_code: "hello" }, /safety_code/],
    ])("rejects %s", (_name, over, re) => {
      expect(() => parse(over)).toThrow(re);
    });

    // The parser owns the pairing rule (wss only, no credentials) and refuses
    // with its own field-naming reason. That rule is stricter than the
    // transport's assertSecureRelayUrl, which also allows cleartext loopback
    // for development: a pairing code never may.
    it.each([
      "https://relay.example.dev",
      "http://localhost:8080",
      "ws://127.0.0.1:8080/v1/tunnel/ws",
      "ws://[::1]:8080/v1/tunnel/ws",
      "ws://evil.example/v1/tunnel/ws",
      "wss://u:p@relay.example.dev/x",
      "wss://",
      "not a url",
    ])("refuses relay %s with the parser's own reason", (relay) => {
      expect(() => parse({ relay_url: relay })).toThrow(/Invalid pairing QR payload: "relay_url"/);
      expect(() => parse({ relay_url: relay })).not.toThrow(/SECURITY VIOLATION/);
    });

    // Every relay the parser accepts also clears the transport's floor, so a
    // second assertSecureRelayUrl inside the parser could never refuse one.
    it.each([
      "wss://relay.example.dev",
      "wss://relay.example.dev:8443/v1/tunnel/ws",
      "wss://relay.example.dev/v1/tunnel/ws?region=eu",
      "WSS://RELAY.EXAMPLE.DEV/v1/tunnel/ws",
      "wss://relay.example.dev/v1/tunnel/ws ",
      "wss://[2001:db8::1]:443/v1/tunnel/ws",
    ])("an accepted relay %s also clears assertSecureRelayUrl", (relay) => {
      const accepted = parse({ relay_url: relay });
      expect(() => assertSecureRelayUrl(accepted.relay_url)).not.toThrow();
    });
  });

  it("validates pairing QR payloads and rejects malformed input", () => {
    const valid = parsePairingQrPayload(
      JSON.stringify({
        v: 1,
        host_id: "mac-1",
        relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        host_x25519_pub_b64: Buffer.alloc(32, 1).toString("base64"),
        pairing_token: Buffer.alloc(16, 2).toString("base64url"),
        safety_code: "482-910",
        expires_at_ms: 1_000 + 60_000,
      }),
      1_000,
    );
    expect(valid.safety_code).toBe("482-910");

    expect(() => parsePairingQrPayload("not-json")).toThrow(/not valid JSON/i);
    expect(() => parsePairingQrPayload(JSON.stringify({ v: 2 }))).toThrow(/Unsupported/i);
  });
});

describe("Inbox gaps filter and dirty file count helpers", () => {
  it("filters sessions by gaps using active ProbeGaps and unobserved subagents", () => {
    const cleanSession = makeSession({
      session_key: "claude:repo-a:1",
      harness: "claude",
      repo_path: "/repo-a",
      worktree_path: "/repo-a",
      active_subagents: [
        {
          agent_id: "sub-1",
          parent_session_id: "claude:repo-a:1",
          kind: "subagent",
          label: "Observed subagent",
          status: "working",
          started_at_ms: 1_700_000_000_000,
          updated_at_ms: 1_700_000_000_000,
          attention_observed: true,
        },
      ],
    });
    const probeGapSession = makeSession({
      session_key: "codex:repo-b:2",
      harness: "codex",
      repo_path: "/repo-b",
      worktree_path: "/repo-b",
    });
    const unobservedSubagentSession = makeSession({
      session_key: "claude:repo-c:3",
      harness: "claude",
      repo_path: "/repo-c",
      worktree_path: "/repo-c",
      active_subagents: [
        {
          agent_id: "sub-2",
          parent_session_id: "claude:repo-c:3",
          kind: "subagent",
          label: "Unobserved subagent",
          status: "working",
          started_at_ms: 1_700_000_000_000,
          updated_at_ms: 1_700_000_000_000,
          attention_observed: false,
        },
      ],
    });

    const probeGaps: ProbeGap[] = [
      {
        id: "gap-1",
        repo_path: "/repo-b",
        label: "Codex probe gap",
        kind: "failed",
        reason: "Codex app-server socket unavailable",
      },
    ];

    const sessions = [cleanSession, probeGapSession, unobservedSubagentSession];
    const filtered = filterInboxSessions(sessions, probeGaps, "gaps");
    expect(filtered.map((s) => s.session_key)).toEqual([
      "codex:repo-b:2",
      "claude:repo-c:3",
    ]);

    // When there are no probe gaps and all subagents are observed, gaps filter returns empty
    expect(filterInboxSessions([cleanSession], [], "gaps")).toEqual([]);
  });

  it("derives dirty file count from dirty_files or workspace_summary without fabricating zero", () => {
    expect(getSessionDirtyFileCount(makeSession({}))).toBeUndefined();
    expect(getSessionDirtyFileCount(makeSession({ dirty_files: 0 }))).toBe(0);
    expect(getSessionDirtyFileCount(makeSession({ dirty_files: 5 }))).toBe(5);
    expect(
      getSessionDirtyFileCount(
        makeSession({
          workspace_summary: {
            total_dirty_files: 3,
            staged_files: 1,
            unstaged_files: 2,
            untracked_files: 0,
            top_files: [],
            truncated: false,
          },
        }),
      ),
    ).toBe(3);
  });
});
