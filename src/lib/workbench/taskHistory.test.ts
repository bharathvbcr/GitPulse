// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { getTaskHistory } from "./client";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => true }));

const revision = (number: number, over: Record<string, unknown> = {}) => ({
  id: "t1", revision: number, updated_at: number, title: `Title ${number}`, description: "", kind: "feature", status: "backlog", priority: 2,
  severity: null, owner: null, due_at: null, labels: [], acceptance_criteria: [], repository_ids: ["r1"], primary_repository_id: "r1",
  home_workspace_id: null, position: 1, ...over,
});
/** As dc-store's `series_response` answers: the cursor is a revision number, and is there on the last page too. */
const reply = (items: unknown[], more: boolean, over: Record<string, unknown> = {}) =>
  vi.mocked(invoke).mockResolvedValueOnce(JSON.stringify({ ok: true, items, total: 9, total_exact: true, shown: items.length, next_cursor: 7, has_more: more, ...over }));
const sent = (call: number) => {
  const args = vi.mocked(invoke).mock.calls[call]?.[1] as { method: string; input: string };
  return [args.method, JSON.parse(args.input)];
};

beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("getTaskHistory", () => {
  it("reads the newest page, then on from its oldest revision until the store has no more", async () => {
    reply([revision(9), revision(7)], true);
    const first = await getTaskHistory("t1");
    expect(first.items.map((item) => item.title)).toEqual(["Title 9", "Title 7"]);
    expect(first.before).toBe(7);
    expect(sent(0)).toEqual(["items.history", { id: "t1", limit: 30, newest_first: true }]);
    reply([revision(6)], false);
    await expect(getTaskHistory("t1", first.before!)).resolves.toMatchObject({ before: null });
    expect(sent(1)).toEqual(["items.history", { id: "t1", limit: 30, newest_first: true, before_revision: 7 }]);
  });

  it("reads a deleted revision, which a restored task's history holds", async () => {
    reply([revision(3), revision(2, { deleted: true })], false);
    expect((await getTaskHistory("t1")).items).toHaveLength(2);
  });

  it.each([
    ["another task's revision", [revision(9, { id: "t2" })], false],
    ["revisions out of order", [revision(7), revision(9)], false],
    ["a repeated revision", [revision(7), revision(7)], false],
    ["more promised after an empty page", [], true],
    ["a row that is not a task", [{ id: "t1", revision: 1 }], false],
  ])("refuses %s", async (_, items, more) => {
    reply(items, more);
    await expect(getTaskHistory("t1")).rejects.toMatchObject({ code: "protocol_error" });
  });

  it("refuses a page that does not go back past where it was asked to", async () => {
    reply([revision(7)], false);
    await expect(getTaskHistory("t1", 7)).rejects.toMatchObject({ code: "protocol_error" });
  });
});
