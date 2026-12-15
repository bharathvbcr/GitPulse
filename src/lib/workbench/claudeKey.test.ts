import { describe, expect, it } from "vitest";
import {
  claudeCredentialProblem,
  claudeCredentialStatus,
  claudeCredentialStoreName,
  claudeKeyProblem,
  claudeModelLabel,
} from "./claudeKey";

describe("claudeModelLabel", () => {
  it("shortens a Claude model id and leaves anything else alone", () => {
    expect(claudeModelLabel("claude-sonnet-5-5")).toBe("Sonnet 5.5");
    expect(claudeModelLabel("claude-opus-5-5")).toBe("Opus 5.5");
    expect(claudeModelLabel("custom-model")).toBe("custom-model");
  });
});

describe("claudeCredentialStoreName", () => {
  it("returns platform-native credential store phrasing", () => {
    expect(claudeCredentialStoreName("macos")).toEqual({ phrase: "the Keychain", label: "Keychain" });
    expect(claudeCredentialStoreName("windows")).toEqual({
      phrase: "Windows Credential Manager",
      label: "Windows Credential Manager",
    });
    expect(claudeCredentialStoreName("linux")).toEqual({
      phrase: "Linux Secret Service",
      label: "Linux Secret Service",
    });
    expect(claudeCredentialStoreName("unknown")).toEqual({
      phrase: "the OS credential store",
      label: "OS credential store",
    });
  });
});

describe("claudeCredentialProblem", () => {
  const account = { name: "main", workspace: "wrkspc_x", source: "default" };
  it("is null when an account or a saved key can run Manvi", () => {
    expect(
      claudeCredentialProblem({
        keySaved: false,
        account,
        accountError: null,
        keyStoreAvailable: true,
        keyStoreError: null,
      }),
    ).toBeNull();
    expect(
      claudeCredentialProblem({
        keySaved: true,
        account: null,
        accountError: null,
        keyStoreAvailable: true,
        keyStoreError: null,
      }),
    ).toBeNull();
    expect(
      claudeCredentialProblem({
        keySaved: false,
        account,
        accountError: null,
        keyStoreAvailable: false,
        keyStoreError: "keyring locked",
      }),
    ).toBeNull();
  });
  it("names an unreadable registry even when a key is saved", () => {
    expect(
      claudeCredentialProblem({
        keySaved: true,
        account: null,
        accountError: "no launcher",
        keyStoreAvailable: true,
        keyStoreError: null,
      }),
    ).toContain("no launcher");
  });
  it("surfaces degraded OS credential store errors when no account is present", () => {
    expect(
      claudeCredentialProblem({
        keySaved: false,
        account: null,
        accountError: null,
        keyStoreAvailable: false,
        keyStoreError: "Secret Service locked",
      }),
    ).toContain("Secret Service locked");
  });
  it("names the absence of both", () => {
    expect(
      claudeCredentialProblem({
        keySaved: false,
        account: null,
        accountError: null,
        keyStoreAvailable: true,
        keyStoreError: null,
      }),
    ).toContain("No Claude credential");
  });
});

describe("claudeCredentialStatus", () => {
  it("reads the registry account with its workspace", () => {
    expect(
      claudeCredentialStatus({
        key_saved: true,
        account: { name: "main", workspace: "wrkspc_01Test", source: "default" },
        account_error: null,
        key_store_available: true,
        key_store_error: null,
      }),
    ).toEqual({
      keySaved: true,
      account: { name: "main", workspace: "wrkspc_01Test", source: "default" },
      accountError: null,
      keyStoreAvailable: true,
      keyStoreError: null,
    });
  });

  it("keeps a broken registry distinct from no registry", () => {
    const broken = claudeCredentialStatus({
      key_saved: false,
      account: null,
      account_error: "no launcher",
      key_store_available: true,
      key_store_error: null,
    });
    expect(broken.accountError).toBe("no launcher");
    const absent = claudeCredentialStatus({ key_saved: false, account: null, account_error: null });
    expect(absent).toEqual({
      keySaved: false,
      account: null,
      accountError: null,
      keyStoreAvailable: true,
      keyStoreError: null,
    });
  });

  it("reads degraded key store status alongside an account", () => {
    const degraded = claudeCredentialStatus({
      key_saved: false,
      account: { name: "main", workspace: null, source: "default" },
      account_error: null,
      key_store_available: false,
      key_store_error: "Secret Service unavailable",
    });
    expect(degraded).toEqual({
      keySaved: false,
      account: { name: "main", workspace: null, source: "default" },
      accountError: null,
      keyStoreAvailable: false,
      keyStoreError: "Secret Service unavailable",
    });
  });

  it("refuses a malformed answer instead of reading it as no key", () => {
    for (const raw of [
      false,
      null,
      {},
      { key_saved: "yes" },
      { key_saved: true, key_store_available: "yes" },
      { key_saved: true, account: { workspace: "w" } },
    ]) {
      expect(() => claudeCredentialStatus(raw), JSON.stringify(raw)).toThrow();
    }
  });
});

describe("claudeKeyProblem", () => {
  it("accepts an Anthropic key, trimmed", () => {
    expect(claudeKeyProblem("  sk-ant-api03-Abc_def-0123456789  ")).toBeNull();
  });

  it("refuses what the backend would refuse", () => {
    for (const raw of [
      "",
      "   ",
      "sk-proj-0123456789abcdefghij",
      "sk-ant-short",
      "sk-ant-api03-has space-0123456789",
      "sk-ant-api03-0123456789abcdef;rm",
      `sk-ant-${"a".repeat(300)}`,
    ]) {
      expect(claudeKeyProblem(raw), raw).not.toBeNull();
    }
  });
});
