import { describe, expect, it } from "vitest";
import { encodeQrMatrix } from "./qr";
import { formatTtlCountdown } from "./client";

describe("encodeQrMatrix", () => {
  it("encodes a v1 PairingQrPayload JSON into a valid square QR matrix and SVG path", () => {
    const payload = JSON.stringify({
      v: 1,
      host_id: "host_abc123",
      relay_url: "wss://relay.waylode.dev",
      host_x25519_pub_b64: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
      pairing_token: "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_ab",
      safety_code: "123-456",
      expires_at_ms: 1_900_000_000_000,
    });
    const qr = encodeQrMatrix(payload);
    // Size = version * 4 + 17 (version >= 1 => >= 21, odd)
    expect(qr.size).toBeGreaterThanOrEqual(21);
    expect((qr.size - 17) % 4).toBe(0);
    expect(qr.modules.length).toBe(qr.size * qr.size);
    // Top-left finder pattern center (3,3) must be dark (1)
    expect(qr.modules[3 * qr.size + 3]).toBe(1);
    // Top-right finder pattern center (3, size - 4) must be dark (1)
    expect(qr.modules[3 * qr.size + (qr.size - 4)]).toBe(1);
    // Bottom-left finder pattern center (size - 4, 3) must be dark (1)
    expect(qr.modules[(qr.size - 4) * qr.size + 3]).toBe(1);
    expect(qr.svgPath.length).toBeGreaterThan(100);
    expect(qr.svgPath.startsWith("M")).toBe(true);
  });

  it("formats PTY consent TTL countdowns cleanly", () => {
    expect(formatTtlCountdown(1900, 1000)).toBe("15m 00s");
    expect(formatTtlCountdown(1065, 1000)).toBe("1m 05s");
    expect(formatTtlCountdown(999, 1000)).toBe("Expired");
  });
});
