import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  REFERRAL_CLAIM_PORTAL_URL,
  formatReceiptPayloadJson,
  generateReferralReceipt,
  getReferralReceiptStatus,
  validateReferralCodeInput,
  type ReferralReceiptPayload,
} from "./referralReceipt";

describe("referralReceipt client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("validates opaque alphanumeric referral codes consistently with Rust", () => {
    expect(validateReferralCodeInput("WLD-9K4M-72QX")).toBeNull();
    expect(validateReferralCodeInput("  abc_1234  ")).toBeNull();
    expect(validateReferralCodeInput("A1B2")).toBeNull();

    expect(validateReferralCodeInput("")).not.toBeNull();
    expect(validateReferralCodeInput("ab1")).not.toBeNull();
    expect(validateReferralCodeInput("-WLD-9K4M")).not.toBeNull();
    expect(validateReferralCodeInput("WLD-9K4M-")).not.toBeNull();
    expect(validateReferralCodeInput("WLD 9K4M")).not.toBeNull();
    expect(validateReferralCodeInput("user@example.com")).not.toBeNull();
    expect(validateReferralCodeInput("/Users/dev/repo")).not.toBeNull();
    expect(validateReferralCodeInput("A".repeat(65))).not.toBeNull();
  });

  it("formats only the five non-PII signed payload fields as JSON", () => {
    const payload: ReferralReceiptPayload = {
      app_version: "0.2.0-beta.2",
      installation_public_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
      nonce: "0123456789abcdef0123456789abcdef",
      referral_code: "WLD-9K4M-72QX",
      timestamp_utc: "2026-12-12T20:30:00Z",
    };

    const parsed = JSON.parse(formatReceiptPayloadJson(payload)) as Record<string, unknown>;
    expect(Object.keys(parsed)).toEqual([
      "app_version",
      "installation_public_key",
      "nonce",
      "referral_code",
      "timestamp_utc",
    ]);
    expect(parsed.referral_code).toBe("WLD-9K4M-72QX");
  });

  it("invokes cmd_referral_receipt_status without creating keys", async () => {
    invokeMock.mockResolvedValueOnce({
      local_activation_verified: true,
      has_installation_key: false,
      app_version: "0.2.0-beta.2",
    });

    const status = await getReferralReceiptStatus();
    expect(invokeMock).toHaveBeenCalledWith("cmd_referral_receipt_status");
    expect(status.has_installation_key).toBe(false);
  });

  it("trims referral code when invoking cmd_referral_generate_receipt", async () => {
    invokeMock.mockResolvedValueOnce({
      receipt: "wlr1.payload.sig",
      payload: {
        app_version: "0.2.0-beta.2",
        installation_public_key: "pk",
        nonce: "nonce",
        referral_code: "WLD-9K4M-72QX",
        timestamp_utc: "2026-12-12T20:30:00Z",
      },
      canonical_payload_json: "{}",
    });

    const generated = await generateReferralReceipt("  WLD-9K4M-72QX  ");
    expect(invokeMock).toHaveBeenCalledWith("cmd_referral_generate_receipt", {
      referralCode: "WLD-9K4M-72QX",
    });
    expect(generated.receipt).toBe("wlr1.payload.sig");
  });

  it("uses an https external claim portal URL", () => {
    expect(REFERRAL_CLAIM_PORTAL_URL.startsWith("https://")).toBe(true);
  });
});
