import { describe, expect, it, vi } from "vitest";
import {
  formatAuditClock,
  formatAuditTimestamp,
  formatStatusBadge,
  formatWatermarkDistance,
  inspectorHeading,
  mergeAuditEntries,
  shortOid,
  virtualWindow,
} from "./timeline";
import type { AuditEntry, BranchWatermark } from "./types";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import { fetchAuditTimeline } from "./client";

function makeEntry(overrides: Partial<AuditEntry>): AuditEntry {
  return {
    id: "evt:1",
    source: "board_event",
    timestamp_ms: 1_700_000_000_000,
    title: "Task #42 moved to Review",
    summary: "Board event #1",
    actor: "mchen",
    branch: null,
    task_id: "task-42",
    revision: 2,
    event_kind: "item.updated",
    payload_summary: null,
    source_oid: null,
    landed_oid: null,
    status: "review",
    reverted_by: null,
    is_reverted: false,
    field_diffs: [],
    ...overrides,
  };
}

describe("audit timeline helpers", () => {
  it("merges paginated pages without duplicate entries", () => {
    const page1 = [makeEntry({ id: "land:3" }), makeEntry({ id: "evt:2" })];
    const page2 = [makeEntry({ id: "evt:2" }), makeEntry({ id: "rev:task-42:1" })];
    const merged = mergeAuditEntries(page1, page2);
    expect(merged.map((e) => e.id)).toEqual(["land:3", "evt:2", "rev:task-42:1"]);
  });

  it("computes virtual window slice bounds and padding", () => {
    const win = virtualWindow(200, 400, 320, 40, 4);
    expect(win.start).toBe(6);
    expect(win.end).toBe(22);
    expect(win.padTop).toBe(240);
    expect(win.padBottom).toBe((200 - 22) * 40);
    expect(virtualWindow(0, 0, 320)).toEqual({ start: 0, end: 0, padTop: 0, padBottom: 0 });
  });

  it("formats UTC timestamps, short OIDs, watermarks, and inspector titles", () => {
    const ms = Date.UTC(2026, 3, 1, 14, 26, 18);
    expect(formatAuditClock(ms)).toBe("14:26:18");
    expect(formatAuditTimestamp(ms)).toBe("2026-04-01 14:26:18 UTC");
    expect(formatAuditClock(0)).toBe("--:--:--");
    expect(shortOid("9f2c4a1b2c3d4e5f")).toBe("9f2c4a1");

    const atTip: BranchWatermark = {
      ref_name: "refs/gitpulse/green/main",
      branch: "main",
      verified_oid: "9f2c4a1000000000000000000000000000000000",
      tip_oid: "9f2c4a1000000000000000000000000000000000",
      ahead_count: 0,
      at_tip: true,
      updated_at_ms: ms,
    };
    expect(formatWatermarkDistance(atTip)).toBe("at tip");
    expect(formatWatermarkDistance({ ...atTip, at_tip: false, ahead_count: 2 })).toBe("tip +2");
    expect(inspectorHeading(makeEntry({ source: "landing" }))).toBe("Landing Inspector");
    expect(inspectorHeading(makeEntry({ source: "task_edit" }))).toBe("Task Revision Inspector");
    expect(formatStatusBadge(makeEntry({ is_reverted: true, status: "confirmed" }))).toBe("Reverted");
  });

  it("invokes cmd_audit_timeline with normalized query parameters", async () => {
    invokeMock.mockResolvedValueOnce({
      entries: [],
      watermarks: [],
      notices: [],
      has_more: false,
      next_cursor: null,
      total_loaded: 0,
    });
    await fetchAuditTimeline({
      repoPath: "/tmp/repo",
      sources: ["landing", "green_ref"],
      branch: "main",
      query: "auth",
      revertedOnly: true,
      cursor: "cur-1",
      limit: 25,
    });
    expect(invokeMock).toHaveBeenCalledWith(
      "cmd_audit_timeline",
      {
        repoPath: "/tmp/repo",
        sources: ["landing", "green_ref"],
        branch: "main",
        query: "auth",
        revertedOnly: true,
        cursor: "cur-1",
        limit: 25,
      },
      undefined,
    );
  });
});
