// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  claudeCredentialProblem,
  claudeCredentialStatus,
  claudeKeyPlace,
  claudeKeyProblem,
  claudeModelLabel,
} from "./claudeKey";

/** A credential store that answered. */
const asked = { keyStoreAvailable: true, keyStoreError: null };

describe("claudeModelLabel", () => {
  it("shortens a Claude model id and leaves anything else alone", () => {
    expect(claudeModelLabel("claude-sonnet-5-5")).toBe("Sonnet 5.5");
    expect(claudeModelLabel("claude-opus-5-5")).toBe("Opus 5.5");
    expect(claudeModelLabel("custom-model")).toBe("custom-model");
  });
});

describe("claudeKeyPlace", () => {
  it("names the keyring and warns about it on Linux only", () => {
    const linux = claudeKeyPlace("linux");
    expect(`Claude API key saved in ${linux.name}.`).toBe("Claude API key saved in your keyring.");
    expect(linux.warning).toContain("an agent at the Native level, can read a key in the Linux keyring without asking.");
    for (const os of ["macos", "windows"] as const) {
      expect(claudeKeyPlace(os)).toEqual({
        name: "the Keychain",
        entry: "Waylode's Keychain entry",
        warning: null,
      });
    }
  });

  it("is what the Manvi pane shows, with the warning only until a key is saved", () => {
    const source = readFileSync("src/lib/components/ManviClaudeModel.svelte", "utf8");
    expect(source).toContain("claudeKeyPlace($hostPlatform.os)");
    expect(source).toContain("Claude API key saved in {place.name}.");
    expect(source).toMatch(/\{#if place\.warning && !keySaved\}/);
  });
});

describe("claudeCredentialProblem", () => {
  const account = { name: "main", workspace: "wrkspc_x", source: "default" };
  it("is null when an account or a saved key can run Manvi", () => {
    expect(claudeCredentialProblem({ keySaved: false, account, accountError: null, ...asked })).toBeNull();
    expect(claudeCredentialProblem({ keySaved: true, account: null, accountError: null, ...asked })).toBeNull();
  });
  it("names an unreadable registry even when a key is saved", () => {
    expect(claudeCredentialProblem({ keySaved: true, account: null, accountError: "no launcher", ...asked })).toContain("no launcher");
  });
  it("does not call a credential store that couldn't be asked an absent key", () => {
    const locked = { keySaved: false, accountError: null, keyStoreAvailable: false, keyStoreError: "keychain locked" };
    expect(claudeCredentialProblem({ ...locked, account })).toBeNull();
    const problem = claudeCredentialProblem({ ...locked, account: null });
    expect(problem).toContain("couldn't check for a saved key: keychain locked");
    expect(problem).not.toContain("no key saved");
  });
  it("names the absence of both", () => {
    expect(claudeCredentialProblem({ keySaved: false, account: null, accountError: null, ...asked })).toContain("No Claude credential");
  });
});

describe("claudeCredentialStatus", () => {
  it("reads the registry account with its workspace", () => {
    expect(
      claudeCredentialStatus({
        key_saved: true,
        account: { name: "main", workspace: "wrkspc_01Test", source: "default" },
        account_error: null,
      }),
    ).toEqual({
      keySaved: true,
      account: { name: "main", workspace: "wrkspc_01Test", source: "default" },
      accountError: null,
      ...asked,
    });
  });

  it("keeps a broken registry distinct from no registry", () => {
    const broken = claudeCredentialStatus({ key_saved: false, account: null, account_error: "no launcher" });
    expect(broken.accountError).toBe("no launcher");
    const absent = claudeCredentialStatus({ key_saved: false, account: null, account_error: null });
    expect(absent).toEqual({ keySaved: false, account: null, accountError: null, ...asked });
  });

  it("keeps the account when the credential store couldn't be asked", () => {
    expect(
      claudeCredentialStatus({
        key_saved: false,
        account: { name: "main", workspace: null, source: "default" },
        account_error: null,
        key_store_available: false,
        key_store_error: "keychain locked",
      }),
    ).toEqual({
      keySaved: false,
      account: { name: "main", workspace: null, source: "default" },
      accountError: null,
      keyStoreAvailable: false,
      keyStoreError: "keychain locked",
    });
  });

  it("refuses a malformed answer instead of reading it as no key", () => {
    for (const raw of [false, null, {}, { key_saved: "yes" }, { key_saved: false, key_store_available: "yes" }, { key_saved: true, account: { workspace: "w" } }]) {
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
