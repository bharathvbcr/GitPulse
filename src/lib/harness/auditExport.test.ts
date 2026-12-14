import { describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: mocks.invoke,
}));

import { generateAuditExport, type AuditExportReport } from "./auditExport";

describe("generateAuditExport", () => {
  it("invokes cmd_audit_export_generate with the request payload", async () => {
    const mockReport: AuditExportReport = {
      repo_path: "/tmp/repo",
      event_count: 1,
      truncated: false,
      freshness: {
        as_of: null,
        last_catch_up: null,
        stale: false,
        truncated: false,
        transcripts: 0,
        transcripts_listed: 0,
        transcripts_unlisted: 0,
        skipped_lines: 0,
        reflog_entries: 0,
        failed_records: 0,
        duplicates_refused: 0,
        error: null,
      },
      sha256: "a".repeat(64),
      content: "{}",
    };
    mocks.invoke.mockResolvedValueOnce(mockReport);

    const res = await generateAuditExport({
      repo_path: "/tmp/repo",
      format: "json",
      limit: 100,
    });

    expect(mocks.invoke).toHaveBeenCalledWith("cmd_audit_export_generate", {
      req: {
        repo_path: "/tmp/repo",
        format: "json",
        limit: 100,
      },
    });
    expect(res).toEqual(mockReport);
  });
});
