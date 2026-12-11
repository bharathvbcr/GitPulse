import { invoke, type IpcOptions } from "../ipc/invoke";
import type { AuditTimelinePage, AuditTimelineQuery } from "./types";

/** Default page size requested per audit timeline page. */
export const AUDIT_PAGE_SIZE = 50;

/**
 * Fetches one normalized, time-sorted page from the unified backend audit
 * timeline (`work_revisions`, `work_events`, `land_identities`, and
 * `refs/gitpulse/green/*`).
 */
export async function fetchAuditTimeline(
  params: AuditTimelineQuery,
  ipcOptions?: IpcOptions,
): Promise<AuditTimelinePage> {
  const args: Record<string, unknown> = {
    repoPath: params.repoPath,
    limit: params.limit ?? AUDIT_PAGE_SIZE,
    revertedOnly: params.revertedOnly ?? false,
  };
  if (params.sources && params.sources.length > 0) {
    args.sources = params.sources;
  }
  const branch = params.branch?.trim();
  if (branch) {
    args.branch = branch;
  }
  const taskId = params.taskId?.trim();
  if (taskId) {
    args.taskId = taskId;
  }
  const query = params.query?.trim();
  if (query) {
    args.query = query;
  }
  if (params.cursor) {
    args.cursor = params.cursor;
  }
  return invoke<AuditTimelinePage>("cmd_audit_timeline", args, ipcOptions);
}
