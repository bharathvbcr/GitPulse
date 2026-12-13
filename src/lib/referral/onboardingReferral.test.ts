import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  generateOnboardingReferralReceipt,
  onboardingStore,
  resetOnboardingReferral,
  setOnboardingReferralCode,
  toggleOnboardingReferral,
} from "../tools/onboardingStore";
import ReferralSettingsSection from "../components/settings/ReferralSettingsSection.svelte";
import SetupWizard from "../components/onboarding/SetupWizard.svelte";

describe("onboardingStore referral opt-in flow", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    resetOnboardingReferral();
  });

  it("starts collapsed with no keys or IPC calls when ignored/skipped", () => {
    const state = get(onboardingStore.referral);
    expect(state.expanded).toBe(false);
    expect(state.code).toBe("");
    expect(state.receipt).toBeNull();
    expect(state.error).toBeNull();
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates before invoking IPC and stores receipt only on explicit generation", async () => {
    toggleOnboardingReferral();
    expect(get(onboardingStore.referral).expanded).toBe(true);

    setOnboardingReferralCode("bad");
    const invalid = await generateOnboardingReferralReceipt();
    expect(invalid).toBeNull();
    expect(invokeMock).not.toHaveBeenCalled();
    expect(get(onboardingStore.referral).error).toContain("between 4 and 64");

    invokeMock.mockResolvedValueOnce({
      receipt: "wlr1.eyJhcHBfdmVyc2lvbiI6IjAuMi4wIn0.c2ln",
      payload: {
        app_version: "0.2.0-beta.2",
        installation_public_key: "pk_base64url",
        nonce: "0123456789abcdef0123456789abcdef",
        referral_code: "WLD-9K4M-72QX",
        timestamp_utc: "2026-12-12T20:30:00Z",
      },
      canonical_payload_json: "{}",
    });

    setOnboardingReferralCode("WLD-9K4M-72QX");
    const generated = await generateOnboardingReferralReceipt();
    expect(generated?.receipt).toBe("wlr1.eyJhcHBfdmVyc2lvbiI6IjAuMi4wIn0.c2ln");
    expect(invokeMock).toHaveBeenCalledWith("cmd_referral_generate_receipt", {
      referralCode: "WLD-9K4M-72QX",
    });
    expect(get(onboardingStore.referral).receipt?.payload.referral_code).toBe("WLD-9K4M-72QX");
  });
});

describe("ReferralSettingsSection and SetupWizard SSR", () => {
  it("renders the two-card offline referral receipt UI in Settings", () => {
    const { body } = render(ReferralSettingsSection, { props: { active: false } });
    expect(body).toContain("1. Enter opaque referral code");
    expect(body).toContain("2. Offline signed activation receipt");
    expect(body).toContain('id="referral-code-input"');
    expect(body).toContain("Generate receipt");
    expect(body).toContain("No key is created and no network request is made");
  });

  it("renders SetupWizard with referral section collapsed by default", () => {
    resetOnboardingReferral();
    onboardingStore.wizard.set({
      open: true,
      tool: "devmap",
      step: "explain",
      focusToolOnly: false,
      preset: "devmap",
    });
    const { body } = render(SetupWizard);
    expect(body).toContain('data-testid="setup-referral-section"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).toContain("Have a referral code?");
    expect(body).not.toContain('aria-label="Optional referral code"');
  });
});
