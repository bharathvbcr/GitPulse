// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { interfaceStore } from "../stores/interfaceStore";
import { canonical } from "./folderSync";
import { applySyncedSettings, readSyncedSettings } from "./folderSyncLive";
import { validateProfileImport, PROFILE_SCHEMA_ID } from "./profiles";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke }));

beforeEach(() => {
  const kept = new Map<string, string>();
  vi.stubGlobal("window", {
    localStorage: {
      getItem: (key: string) => kept.get(key) ?? null,
      setItem: (key: string, value: string) => void kept.set(key, value),
      removeItem: (key: string) => void kept.delete(key),
    },
  });
});

/** A yes to sending something to a model belongs to one computer. */
const ANSWERS = { auto_verify: true, autoVerify: true, claude_allowed: true, manvi_steward: { claude_allowed: true } };

describe("the answers about using a model", () => {
  it("are not in what the settings folder or a profile holds", () => {
    expect(canonical(readSyncedSettings())).not.toMatch(/auto_?verify|claude_?allowed|manvi_?steward/i);
  });

  it("cannot be set by a file from the folder or by an imported profile", async () => {
    const before = canonical(get(interfaceStore));
    const { refused } = await applySyncedSettings(ANSWERS);
    expect(refused).toEqual(expect.arrayContaining(Object.keys(ANSWERS)));
    const imported = validateProfileImport({ schema: PROFILE_SCHEMA_ID, name: "Team", settings: ANSWERS });
    expect(imported.ok && Object.keys(imported.patch)).toEqual([]);
    expect(canonical(get(interfaceStore))).toBe(before);
    expect(invoke).not.toHaveBeenCalled();
  });
});
