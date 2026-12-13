import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const invokeMock = vi.fn();
let tauriRuntime = true;

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("../platform", () => ({
  isTauri: () => tauriRuntime,
}));

import {
  buildReferralPayloadPreview,
  validateReferralCodeInput,
  type DeepLinkRouteSummary,
  type ReferralClaimResult,
  type ReferralStatus,
} from "./client";
import { referralStore } from "./referralStore";

const BASE_STATUS: ReferralStatus = {
  claimed: [],
  dismissed_codes: [],
  dismissed_permanently: false,
  install_pubkey: null,
  app_version: "0.2.0-beta.2",
  endpoint: "https://waylode.dev/api/v1/referrals/claim",
};

function referralDeepLink(code: string): DeepLinkRouteSummary {
  return {
    kind: "referral",
    scheme: "waylode",
    legacy_scheme: false,
    repo_path: null,
    file: null,
    line: null,
    column: null,
    task_id: null,
    session_id: null,
    pr_owner: null,
    pr_repo: null,
    pr_number: null,
    invite_code: null,
    admin_fp: null,
    referral_code: code,
    trusted: false,
    trust_required: true,
    trust_reason: "Explicit user confirmation is required before submitting a referral claim.",
  };
}

describe("referral client & store", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    tauriRuntime = true;
    referralStore.reset();
  });

  it("validates opaque referral codes strictly", () => {
    expect(validateReferralCodeInput("ABC12345")).toBeNull();
    expect(validateReferralCodeInput("WLD-9K4M-72QX")).toBeNull();
    expect(validateReferralCodeInput("")).toBeTruthy();
    expect(validateReferralCodeInput("ab")).toBeTruthy();
    expect(validateReferralCodeInput("../etc")).toBeTruthy();
    expect(validateReferralCodeInput("user@example.com")).toBeTruthy();
  });

  it("formats a readable JSON preview without PII or repository paths", () => {
    const json = buildReferralPayloadPreview("WLD-9K4M-72QX", BASE_STATUS, "2026-12-13T04:00:00Z");
    const parsed = JSON.parse(json) as Record<string, string>;
    expect(Object.keys(parsed)).toEqual([
      "code",
      "install_pubkey",
      "app_version",
      "nonce",
      "timestamp",
    ]);
    expect(parsed.code).toBe("WLD-9K4M-72QX");
    expect(parsed.app_version).toBe("0.2.0-beta.2");
    expect(parsed.timestamp).toBe("2026-12-13T04:00:00Z");
  });

  it("opens confirmation dialog on deep link without submitting anything", async () => {
    invokeMock.mockResolvedValueOnce(BASE_STATUS);

    await referralStore.handleDeepLink(referralDeepLink("ABC12345"));

    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_referral_status");
    const state = get(referralStore);
    expect(state.open).toBe(true);
    expect(state.code).toBe("ABC12345");
    expect(state.source).toBe("deep-link");
  });

  it("does not open dialog if user permanently dismissed referral prompts", async () => {
    invokeMock.mockResolvedValueOnce({
      ...BASE_STATUS,
      dismissed_permanently: true,
    });

    await referralStore.handleDeepLink(referralDeepLink("ABC12345"));
    expect(get(referralStore).open).toBe(false);
  });

  it("submits claim only on explicit confirm and refreshes status", async () => {
    const claimResult: ReferralClaimResult = {
      accepted: true,
      already_claimed: false,
      record: {
        code: "ABC12345",
        claimed_at: "2026-12-13T04:00:00Z",
        install_pubkey: "ed25519:7f3a000000000000000000000000000000000000000000000000000000009c12",
      },
      proof: {
        app_version: "0.2.0-beta.2",
        code: "ABC12345",
        install_pubkey: "ed25519:7f3a000000000000000000000000000000000000000000000000000000009c12",
        nonce: "0123456789abcdef0123456789abcdef",
        timestamp: "2026-12-13T04:00:00Z",
      },
      signature: "ab".repeat(64),
    };
    invokeMock
      .mockResolvedValueOnce(BASE_STATUS) // openDialog -> refreshStatus
      .mockResolvedValueOnce(claimResult) // submit
      .mockResolvedValueOnce({
        ...BASE_STATUS,
        claimed: [claimResult.record],
        install_pubkey: claimResult.record.install_pubkey,
      });

    referralStore.openDialog("ABC12345", "manual");
    const result = await referralStore.confirmClaim();

    expect(result).toEqual(claimResult);
    expect(invokeMock).toHaveBeenCalledWith("cmd_referral_claim_submit", { code: "ABC12345" });
    expect(get(referralStore).lastResult).toEqual(claimResult);
  });

  it("dismisses pending referral without calling submit", async () => {
    invokeMock
      .mockResolvedValueOnce(BASE_STATUS)
      .mockResolvedValueOnce({
        ...BASE_STATUS,
        dismissed_codes: ["ABC12345"],
        dismissed_permanently: true,
      });

    referralStore.openDialog("ABC12345", "deep-link");
    await referralStore.dismiss("ABC12345", true);

    expect(get(referralStore).open).toBe(false);
    expect(invokeMock).toHaveBeenCalledWith("cmd_referral_claim_dismiss", {
      code: "ABC12345",
      permanent: true,
    });
    expect(invokeMock).not.toHaveBeenCalledWith(
      "cmd_referral_claim_submit",
      expect.anything(),
    );
  });
});
