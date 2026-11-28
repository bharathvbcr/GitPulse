/**
 * Pure helpers behind the Diagnostics modal's "Log files" section: what to say
 * about the log directory, and the text a person pastes into an issue.
 */
import { LOG_RETENTION_DAYS, type LogFilesReport } from "./logFiles";

const MIB = 1024 * 1024;

/** "1.4 MB", "312 KB", "0 B": sizes as a person reads them. */
export function formatLogBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes >= MIB) return `${(bytes / MIB).toFixed(bytes >= 10 * MIB ? 0 : 1)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${Math.round(bytes)} B`;
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Writes every occurrence of the home directory as `~`, so a report that is
 * pasted into a public issue does not carry the person's account name.
 *
 * A match must end at a path boundary: `/Users/ann` is not the start of
 * `/Users/annabel`. Both separators of a Windows home are covered. An unknown
 * or root-length home is left alone rather than turning every `/` into `~`.
 */
export function scrubHomeDir(text: string, homeDir: string): string {
  const home = homeDir.trim().replace(/[\\/]+$/, "");
  if (home.length < 2) return text;
  const variants = new Set([home, home.replace(/\\/g, "/"), home.replace(/\//g, "\\")]);
  let scrubbed = text;
  for (const variant of variants) {
    scrubbed = scrubbed.replace(new RegExp(`${escapeRegExp(variant)}(?![A-Za-z0-9_-])`, "g"), "~");
  }
  return scrubbed;
}

function scrubbedHome(logs: LogFilesReport | null): boolean {
  return !!logs && logs.home_dir.trim().replace(/[\\/]+$/, "").length >= 2;
}

export interface LogFilesNotice {
  tone: "warn" | "info";
  text: string;
}

/** Everything the section must say that is not a plain fact: capped, degraded, prune errors. */
export function logFilesNotices(report: LogFilesReport): LogFilesNotice[] {
  const notices: LogFilesNotice[] = [];
  if (report.degraded) {
    notices.push({ tone: "warn", text: `This list is incomplete: ${report.degraded}` });
  }
  if (report.capped_short) {
    notices.push({
      tone: "warn",
      text: `The size cap (${formatLogBytes(report.max_total_bytes)}) removed a file newer than ${report.retention_days} days, so the record covers less than the full ${report.retention_days}-day window.`,
    });
  }
  const prune = report.last_prune;
  if (prune && prune.errors.length > 0) {
    const shown = prune.errors.slice(0, 3).join("; ");
    const more = prune.errors.length > 3 ? ` (and ${prune.errors.length - 3} more)` : "";
    notices.push({
      tone: "warn",
      text: `The last cleanup could not remove ${prune.errors.length} file${prune.errors.length === 1 ? "" : "s"}: ${shown}${more}`,
    });
  }
  if (!report.dir) {
    notices.push({ tone: "info", text: "This build keeps no durable log files." });
  }
  return notices;
}

/** The retention line: "Kept for 7 days, up to 50 MB." */
export function retentionLabel(report: LogFilesReport | null): string {
  const days = report?.retention_days ?? LOG_RETENTION_DAYS;
  const cap = report && report.max_total_bytes > 0 ? `, up to ${formatLogBytes(report.max_total_bytes)}` : "";
  return `Kept for ${days} days${cap}.`;
}

export interface IssueReportInput {
  /** The modal's full report (frontend + backend + durable tail). */
  report: string;
  version: string;
  /** Host OS as the frontend knows it, e.g. "macos". */
  os: string;
  userAgent: string;
  /** Null when the log-file commands could not be read. */
  logs: LogFilesReport | null;
  logsError?: string | null;
  generatedAt: Date;
}

/**
 * The text copied by "Report an issue": an environment header, then the full
 * report, with the home directory written as `~` everywhere. Nothing here goes
 * in a URL; the caller puts it on the clipboard.
 */
export function buildIssueReport(input: IssueReportInput): string {
  const { logs } = input;
  const header = [
    "Waylode issue report",
    `Generated: ${input.generatedAt.toISOString()}`,
    `App version: ${input.version}`,
    `OS: ${input.os || "unknown"}`,
    ...(input.userAgent ? [`Webview: ${input.userAgent}`] : []),
    logs
      ? `Log folder: ${logs.dir_display || "(none: this build keeps no durable log)"}`
      : `Log folder: unavailable (${input.logsError || "could not be read"})`,
    `Log retention: ${retentionLabel(logs)}`,
    ...(logs
      ? [
          `Log files: ${logs.files.length}, ${formatLogBytes(logs.total_bytes)}${logs.oldest_retained_utc ? `, oldest ${logs.oldest_retained_utc}` : ""}`,
          `Detailed logging: ${logs.detailed ? "on" : "off"}`,
          ...logFilesNotices(logs).filter((n) => n.tone === "warn").map((n) => `Log note: ${n.text}`),
        ]
      : []),
    "",
    scrubbedHome(logs)
      ? "Review before posting: local paths are shortened to ~, but command output may still name private repositories."
      : "Review before posting: the home folder is unknown, so local paths were NOT shortened.",
    "",
  ].join("\n");
  return scrubHomeDir(`${header}\n${input.report}`, logs?.home_dir ?? "");
}
