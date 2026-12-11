import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AuditTimelineView from "./AuditTimelineView.svelte";
import type { AuditTimelinePage } from "../audit/types";

const SAMPLE_PAGE: AuditTimelinePage = {
  watermarks: [
    {
      ref_name: "refs/gitpulse/green/main",
      branch: "main",
      verified_oid: "9f2c4a1000000000000000000000000000000000",
      tip_oid: "deadbeef00000000000000000000000000000000",
      ahead_count: 2,
      at_tip: false,
      updated_at_ms: Date.UTC(2026, 3, 1, 14, 26, 19),
    },
    {
      ref_name: "refs/gitpulse/green/release/0.2",
      branch: "release/0.2",
      verified_oid: "4c8d12a000000000000000000000000000000000",
      tip_oid: "4c8d12a000000000000000000000000000000000",
      ahead_count: 0,
      at_tip: true,
      updated_at_ms: Date.UTC(2026, 3, 1, 11, 18, 34),
    },
  ],
  notices: [
    {
      source: "ledger",
      message: "Ledger database (.devcouncil/ledger.sqlite) is not present; landing records are unavailable.",
    },
  ],
  entries: [
    {
      id: "land:1",
      source: "landing",
      timestamp_ms: Date.UTC(2026, 3, 1, 14, 26, 18),
      title: "Landed a14b2c0 -> 9f2c4a1 on main",
      summary: "Source a14b2c0 recorded onto refs/heads/main (confirmed)",
      actor: "mchen",
      branch: "refs/heads/main",
      task_id: "task-42",
      revision: null,
      event_kind: null,
      payload_summary: null,
      source_oid: "a14b2c0000000000000000000000000000000000",
      landed_oid: "9f2c4a1000000000000000000000000000000000",
      status: "confirmed",
      reverted_by: "d81e30f000000000000000000000000000000000",
      is_reverted: true,
      field_diffs: [],
    },
    {
      id: "rev:task-42:4",
      source: "task_edit",
      timestamp_ms: Date.UTC(2026, 3, 1, 12, 44, 9),
      title: "Task task-42 · Rev 4 · Updated Status",
      summary: "Auth retry",
      actor: "kpatel",
      branch: null,
      task_id: "task-42",
      revision: 4,
      event_kind: null,
      payload_summary: null,
      source_oid: null,
      landed_oid: null,
      status: "review",
      reverted_by: null,
      is_reverted: false,
      field_diffs: [
        { field: "Status", before: "in_progress", after: "review" },
      ],
    },
  ],
  has_more: true,
  next_cursor: '{"events":[1700000000,1]}',
  total_loaded: 2,
};

describe("AuditTimelineView", () => {
  it("renders branch watermarks, source filters, non-blocking notices, and inspector details", () => {
    const { body } = render(AuditTimelineView, {
      props: { initialPage: SAMPLE_PAGE },
    });

    // Top verified watermarks strip
    expect(body).toContain("Verified Watermarks");
    expect(body).toContain("main · green 9f2c4a1 (tip +2)");
    expect(body).toContain("release/0.2 · green 4c8d12a (at tip)");

    // Non-blocking partial-source notice
    expect(body).toContain(".devcouncil/ledger.sqlite");

    // Source chips and revert-only switch
    expect(body).toContain("Task edits");
    expect(body).toContain("Board events");
    expect(body).toContain("Landings");
    expect(body).toContain("Green refs");
    expect(body).toContain("Reverted only");

    // Selected landing inspector fields and deep links
    expect(body).toContain("Landing Inspector");
    expect(body).toContain("refs/heads/main");
    expect(body).toContain("a14b2c0");
    expect(body).toContain("9f2c4a1");
    expect(body).toContain("d81e30f");
    expect(body).toContain("Open task");
    expect(body).toContain("Inspect commit diff");
    expect(body).toContain("Inspect revert commit");
    expect(body).toContain("Load more events");
  });

  it("renders field-by-field diff when a task revision entry is selected", () => {
    const taskOnlyPage: AuditTimelinePage = {
      ...SAMPLE_PAGE,
      notices: [],
      entries: [SAMPLE_PAGE.entries[1]],
      has_more: false,
      next_cursor: null,
      total_loaded: 1,
    };
    const { body } = render(AuditTimelineView, {
      props: { initialPage: taskOnlyPage },
    });
    expect(body).toContain("Task Revision Inspector");
    expect(body).toContain("Field Changes");
    expect(body).toContain("in_progress");
    expect(body).toContain("review");
    expect(body).toContain("Open task");
  });
});
