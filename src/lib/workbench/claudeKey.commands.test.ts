// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The backend commands behind the credential form. */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { claudeKey } from "./claudeKey";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("claudeKey commands", () => {
  it("reads the credential status through its decoder", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ key_saved: true, account: null, account_error: null });
    await expect(claudeKey.status()).resolves.toEqual({ keySaved: true, account: null, accountError: null, keyStoreAvailable: true, keyStoreError: null });
    expect(vi.mocked(invoke).mock.calls[0]?.[0]).toBe("cmd_claude_key_status");
    vi.mocked(invoke).mockResolvedValueOnce({ key_saved: "yes" });
    await expect(claudeKey.status()).rejects.toThrow("Unexpected Claude credential status");
  });

  it("saves the key without surrounding space, and removes it", async () => {
    await claudeKey.save("  sk-test-placeholder\n");
    await claudeKey.remove();
    expect(vi.mocked(invoke).mock.calls.map((call) => [call[0], call[1]])).toEqual([
      ["cmd_claude_key_save", { key: "sk-test-placeholder" }],
      ["cmd_claude_key_delete", undefined],
    ]);
  });
});
