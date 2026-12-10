import type {
  PullRequestTimelineItem,
  PullRequestTimelinePage,
  RunOutcome,
  WorkflowJobInfo,
  WorkflowJobLog,
  WorkflowRunJobs,
} from "./types";

export type TimelineFilter = "all" | "reviews" | "comments";

export interface LogLineMatch {
  lineNumber: number;
  text: string;
  matched: boolean;
}

export interface FilteredLogResult {
  lines: LogLineMatch[];
  totalLines: number;
  matchCount: number;
}

/**
 * Splits a job failure log into 1-indexed lines and flags matches for a
 * case-insensitive client-side search query.
 */
export function filterLogLines(content: string, query: string): FilteredLogResult {
  if (!content) {
    return { lines: [], totalLines: 0, matchCount: 0 };
  }
  const rawLines = content.replace(/\r\n/g, "\n").split("\n");
  if (rawLines.length > 0 && rawLines[rawLines.length - 1] === "") {
    rawLines.pop();
  }
  const needle = query.trim().toLowerCase();
  let matchCount = 0;
  const lines: LogLineMatch[] = rawLines.map((text, idx) => {
    const matched = needle.length > 0 && text.toLowerCase().includes(needle);
    if (matched) matchCount += 1;
    return { lineNumber: idx + 1, text, matched };
  });
  return { lines, totalLines: lines.length, matchCount };
}

export interface AgentCiFailureInput {
  runId: number;
  runTitle: string;
  job: WorkflowJobInfo;
  logContent: string;
  searchQuery?: string;
  prNumber?: number | null;
}

const MAX_AGENT_EXCERPT_CHARS = 4000;
const MAX_AGENT_EXCERPT_LINES = 80;

/**
 * Formats a concise, structured CI failure prompt for the terminal agent or
 * Mavi. When a search filter is active and matches lines, those matching lines
 * are prioritized; otherwise the trailing lines of the failure log are sent.
 */
export function formatCiFailureForAgent(input: AgentCiFailureInput): string {
  const { runId, runTitle, job, logContent, searchQuery = "", prNumber } = input;
  const failedSteps = job.steps.filter((s) => s.outcome === "failed").map((s) => `${s.number}. ${s.name}`);

  const headerLines = [
    prNumber ? `CI failure on PR #${prNumber}` : `CI failure on workflow run #${runId}`,
    runTitle ? `Run: ${runTitle} (#${runId})` : `Run: #${runId}`,
    `Job: ${job.name} (${job.conclusion || job.status || job.outcome})`,
  ];
  if (failedSteps.length > 0) {
    headerLines.push(`Failed step(s): ${failedSteps.join(", ")}`);
  }
  if (job.url) {
    headerLines.push(`URL: ${job.url}`);
  }

  let excerpt = "";
  const trimmedQuery = searchQuery.trim();
  if (logContent.trim()) {
    const { lines, matchCount } = filterLogLines(logContent, trimmedQuery);
    const chosen = trimmedQuery && matchCount > 0
      ? lines.filter((l) => l.matched).slice(-MAX_AGENT_EXCERPT_LINES).map((l) => `L${l.lineNumber}: ${l.text}`)
      : lines.slice(-MAX_AGENT_EXCERPT_LINES).map((l) => l.text);
    excerpt = chosen.join("\n");
    if (excerpt.length > MAX_AGENT_EXCERPT_CHARS) {
      excerpt = `…(truncated)…\n${excerpt.slice(excerpt.length - MAX_AGENT_EXCERPT_CHARS)}`;
    }
  }

  const sections = [headerLines.join("\n")];
  if (excerpt) {
    const label = trimmedQuery ? `Filtered failure log (query: "${trimmedQuery}"):` : "Failure log excerpt:";
    sections.push(`${label}\n\`\`\`\n${excerpt}\n\`\`\``);
  }
  sections.push("Please diagnose the root cause of this CI failure and propose a fix.");
  return sections.join("\n\n");
}

/** Filters PR timeline items by the selected chip (`all`, `reviews`, `comments`). */
export function filterTimelineItems(
  items: readonly PullRequestTimelineItem[],
  filter: TimelineFilter,
): PullRequestTimelineItem[] {
  if (filter === "all") return [...items];
  if (filter === "reviews") return items.filter((item) => item.kind === "review");
  return items.filter((item) => item.kind === "comment");
}

export function timelineFilterCounts(items: readonly PullRequestTimelineItem[]): Record<TimelineFilter, number> {
  let reviews = 0;
  let comments = 0;
  for (const item of items) {
    if (item.kind === "review") reviews += 1;
    else if (item.kind === "comment") comments += 1;
  }
  return { all: items.length, reviews, comments };
}

/** Human-readable label for a GitHub PullRequestReview `state`. */
export function reviewVerdictLabel(state: string): string {
  switch (state.toUpperCase()) {
    case "APPROVED":
      return "Approved";
    case "CHANGES_REQUESTED":
      return "Changes requested";
    case "COMMENTED":
      return "Reviewed";
    case "DISMISSED":
      return "Dismissed";
    case "PENDING":
      return "Pending review";
    default:
      return state ? state.toLowerCase().replace(/_/g, " ") : "Review";
  }
}

/** Semantic `gp-chip` data-tone for a PullRequestReview `state`. */
export function reviewVerdictTone(state: string): "ok" | "danger" | "warn" | "neutral" {
  switch (state.toUpperCase()) {
    case "APPROVED":
      return "ok";
    case "CHANGES_REQUESTED":
      return "danger";
    case "PENDING":
      return "warn";
    default:
      return "neutral";
  }
}

/** Semantic `gp-chip` data-tone for a Rust-classified `RunOutcome`. */
export function outcomeTone(outcome: RunOutcome): "ok" | "danger" | "warn" | "accent" | "neutral" {
  switch (outcome) {
    case "passed":
      return "ok";
    case "failed":
      return "danger";
    case "in_flight":
      return "accent";
    case "needs_person":
      return "warn";
    case "cancelled":
    case "unknown":
    default:
      return "neutral";
  }
}

/** Concise status label for a check, job, or step. */
export function outcomeStatusLabel(outcome: RunOutcome, status: string, conclusion: string): string {
  if (conclusion) return conclusion.replace(/_/g, " ");
  if (status) return status.replace(/_/g, " ");
  return outcome.replace(/_/g, " ");
}

/** Formats elapsed time between two ISO timestamps, or empty when incomplete. */
export function formatDuration(startedAt: string, completedAt: string): string {
  if (!startedAt || !completedAt) return "";
  const start = Date.parse(startedAt);
  const end = Date.parse(completedAt);
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return "";
  const totalSec = Math.round((end - start) / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  return `${(kb / 1024).toFixed(1)} MB`;
}

/**
 * Calm informational notice for non-failed jobs so cancelled, skipped,
 * passed, and still-running jobs are never treated as failures.
 */
export function nonFailedJobNotice(job: WorkflowJobInfo): string | null {
  if (job.outcome === "failed") return null;
  if (job.outcome === "in_flight") {
    return "This job is still running; failure logs will be available once it completes.";
  }
  if (job.outcome === "cancelled") {
    return "This job was cancelled before producing a failure log.";
  }
  if (job.conclusion === "skipped") {
    return "This job was skipped; no failure log exists.";
  }
  if (job.outcome === "passed") {
    return "This job passed — no failure logs to inspect.";
  }
  if (job.outcome === "needs_person") {
    return "This job is waiting for manual approval or action.";
  }
  return "No failure logs are available for this job.";
}

/** Bounded key-value cache that evicts the oldest key once full. */
export class BoundedCache<T> {
  private readonly store = new Map<string, T>();
  private readonly maxEntries: number;

  constructor(maxEntries = 64) {
    this.maxEntries = maxEntries;
  }

  get(key: string): T | undefined {
    return this.store.get(key);
  }

  set(key: string, value: T): void {
    if (this.store.has(key)) {
      this.store.delete(key);
    } else if (this.store.size >= this.maxEntries) {
      const oldest = this.store.keys().next().value;
      if (oldest !== undefined) this.store.delete(oldest);
    }
    this.store.set(key, value);
  }

  delete(key: string): void {
    this.store.delete(key);
  }

  clear(): void {
    this.store.clear();
  }
}

/** Cache of loaded PR timeline state keyed by `(repoPath, number, headOid)`. */
export const prTimelineCache = new BoundedCache<PullRequestTimelinePage>(48);
/** Cache of workflow run jobs keyed by `(repoPath, runId, cacheKey)`. */
export const runJobsCache = new BoundedCache<WorkflowRunJobs>(48);
/** Cache of job failure logs keyed by `(repoPath, jobId, cacheKey)`. */
export const jobLogCache = new BoundedCache<WorkflowJobLog>(48);

export function prTimelineCacheKey(repoPath: string, number: number, headOid: string): string {
  return `${repoPath}::${number}::${headOid}`;
}

export function runJobsCacheKey(repoPath: string, runId: number, cacheKey = ""): string {
  return `${repoPath}::${runId}::${cacheKey}`;
}

export function jobLogCacheKey(repoPath: string, jobId: number, cacheKey = ""): string {
  return `${repoPath}::${jobId}::${cacheKey}`;
}

/** Appends a newly fetched timeline page while deduplicating item ids. */
export function mergeTimelinePages(
  existing: PullRequestTimelinePage | null,
  next: PullRequestTimelinePage,
): PullRequestTimelinePage {
  if (!existing) return next;
  const seen = new Set(existing.items.map((item) => item.id));
  const merged = [...existing.items];
  for (const item of next.items) {
    if (!seen.has(item.id)) {
      seen.add(item.id);
      merged.push(item);
    }
  }
  return {
    number: next.number,
    items: merged,
    requested_reviewers: next.requested_reviewers.length > 0 ? next.requested_reviewers : existing.requested_reviewers,
    total_count: next.total_count,
    has_next_page: next.has_next_page,
    end_cursor: next.end_cursor,
  };
}
