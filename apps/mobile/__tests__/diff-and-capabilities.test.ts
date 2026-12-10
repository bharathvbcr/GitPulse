import { describe, expect, it } from "vitest";
import { computeWordDiff, parseUnifiedDiffToFlatLines } from "../src/diff/mobileDiff";
import { assertSecureRelayUrl } from "../src/client/noiseRelayTransport";
import {
  deriveCapabilityBadges,
  deriveSafetyCodeFromHostKey,
  parsePairingQrPayload,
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
    const hostKeyB64 = Buffer.alloc(32, 7).toString("base64");
    const derivedSafetyCode = deriveSafetyCodeFromHostKey(hostKeyB64);
    const mismatchedSafetyCode = derivedSafetyCode === "000-000" ? "111-111" : "000-000";
    const good = {
      v: 1,
      host_id: "mac-1",
      relay_url: "wss://relay.example.dev/v1/tunnel/ws",
      host_x25519_pub_b64: hostKeyB64,
      pairing_token: Buffer.alloc(16, 9).toString("base64url"),
      safety_code: derivedSafetyCode,
      expires_at_ms: NOW + 5 * 60_000,
    };
    const parse = (over: Record<string, unknown>) =>
      parsePairingQrPayload(JSON.stringify({ ...good, ...over }), NOW);

    it("accepts a well-formed payload with matching key-derived safety code", () => {
      expect(parse({}).safety_code).toBe(derivedSafetyCode);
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
      ["missing safety code", { safety_code: undefined }, /missing "safety_code"/],
      ["mismatched safety code", { safety_code: mismatchedSafetyCode }, /key-derived safety code/],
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
    const keyB64 = Buffer.alloc(32, 1).toString("base64");
    const expectedCode = deriveSafetyCodeFromHostKey(keyB64);
    const valid = parsePairingQrPayload(
      JSON.stringify({
        v: 1,
        host_id: "mac-1",
        relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        host_x25519_pub_b64: keyB64,
        pairing_token: Buffer.alloc(16, 2).toString("base64url"),
        safety_code: expectedCode,
        expires_at_ms: 1_000 + 60_000,
      }),
      1_000,
    );
    expect(valid.safety_code).toBe(expectedCode);

    expect(() => parsePairingQrPayload("not-json")).toThrow(/not valid JSON/i);
    expect(() => parsePairingQrPayload(JSON.stringify({ v: 2 }))).toThrow(/Unsupported/i);
  });
});
