/**
 * Mavi threads the quit question must name.
 *
 * When Mavi threads run inside `waylode-ptyd` (`hosted: true`), quitting the
 * GUI detaches instead of stopping them, so no active-turn quit warning is
 * needed. When Mavi threads run in-process (`hosted: false`, e.g. Windows),
 * quitting ends them via `mavi::stop_all`, so threads in the middle of a turn
 * are listed. Only threads in the middle of a turn are at risk: an idle thread
 * loses nothing but its process, and resumes from its conversation. Messages
 * queued behind a running turn are named too: the quit does not send them, and
 * they come back as the thread's draft.
 */
import type { MaviSummary } from "./types";
import type { ThreadRecord } from "./threads";

export interface MaviAtRisk {
  label: string;
  repoPath: string;
  /** The conversation can be resumed in Mavi after relaunching. */
  resumable: boolean;
}

export interface MaviQuitRiskOptions {
  /** True when Mavi sessions are hosted by `waylode-ptyd` and survive GUI exit. */
  hosted?: boolean;
}

export function maviQuitRisks(
  records: readonly ThreadRecord[],
  summaryOf: (record: ThreadRecord) => Pick<MaviSummary, "phase"> | null,
  queuedOf: (record: ThreadRecord) => number = () => 0,
  options: MaviQuitRiskOptions = {},
): MaviAtRisk[] {
  if (options.hosted) return [];
  return records
    .filter((record) => {
      const phase = summaryOf(record)?.phase;
      return phase === "working" || phase === "approval";
    })
    .map((record) => {
      const queued = queuedOf(record);
      // Queued messages are not sent by a quit; they come back as the draft.
      const note =
        queued > 0
          ? ` (${queued} queued ${queued === 1 ? "message" : "messages"}, kept as a draft)`
          : "";
      return {
        label: `Mavi: ${record.title}${note}`,
        repoPath:
          record.target.kind === "local"
            ? record.target.root
            : `${record.target.host}:${record.target.dir}`,
        resumable: !!record.conversationId,
      };
    });
}
