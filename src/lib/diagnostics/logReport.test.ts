import { describe, expect, it } from "vitest";
import type { LogFilesReport } from "./logFiles";
import {
  buildIssueReport,
  formatLogBytes,
  logFilesNotices,
  retentionLabel,
  scrubHomeDir,
} from "./logReport";

function logs(overrides: Partial<LogFilesReport> = {}): LogFilesReport {
  return {
    dir: "/Users/ann/Library/Logs/Waylode",
    dir_display: "~/Library/Logs/Waylode",
    home_dir: "/Users/ann",
    retention_days: 7,
    max_total_bytes: 50 * 1024 * 1024,
    total_bytes: 3 * 1024 * 1024,
    files: [],
    oldest_retained_utc: "2026-11-21T10:00:00Z",
    capped_short: false,
    detailed: false,
    last_prune: null,
    degraded: null,
    ...overrides,
  };
}

describe("scrubHomeDir", () => {
  it("replaces every occurrence of the home directory with ~", () => {
    const text =
      "open /Users/ann/Code/x failed; log /Users/ann/Library/Logs/a.log; again /Users/ann";
    expect(scrubHomeDir(text, "/Users/ann")).toBe(
      "open ~/Code/x failed; log ~/Library/Logs/a.log; again ~",
    );
  });

  it("does not eat a longer name that merely starts the same", () => {
    expect(scrubHomeDir("/data/annabel/x and /data/ann/x", "/data/ann")).toBe(
      "/data/annabel/x and ~/x",
    );
  });

  it("scrubs another account's home too, even when the real home is known", () => {
    expect(scrubHomeDir("/Users/annabel/x and /Users/ann/x", "/Users/ann")).toBe("~/x and ~/x");
    expect(scrubHomeDir("/home/runner/work and /Users/bob/x", "/Users/ann")).toBe("~/work and ~/x");
  });

  it("matches a Windows home in any letter case, and a Unix one only as written", () => {
    expect(scrubHomeDir("c:\\users\\ANN\\x", "C:\\Users\\Ann")).toBe("~\\x");
    expect(scrubHomeDir("/data/ANN/x", "/data/ann")).toBe("/data/ANN/x");
  });

  it("scrubs the doubled backslashes a debug-printed Rust string holds", () => {
    expect(scrubHomeDir('path: "C:\\\\Users\\\\Ann\\\\work"', "C:\\Users\\Ann")).toBe(
      'path: "~\\\\work"',
    );
  });

  it("applies the generic home shapes when the real home is unknown", () => {
    expect(scrubHomeDir("D:/Users/Carol/x E:\\users\\dave", "")).toBe("~/x ~");
    expect(scrubHomeDir("/Users/bob/Code/y", "")).toBe("~/Code/y");
    expect(scrubHomeDir("/Users /homes/x /usr/local", "")).toBe("/Users /homes/x /usr/local");
  });

  it("covers both separators of a Windows home and a trailing slash", () => {
    expect(scrubHomeDir("C:\\Users\\ann\\a and C:/Users/ann/b", "C:\\Users\\ann\\")).toBe(
      "~\\a and ~/b",
    );
  });

  it("leaves non-home text alone when the home is unknown or only a root", () => {
    expect(scrubHomeDir("/a/b", "")).toBe("/a/b");
    expect(scrubHomeDir("/a/b", "/")).toBe("/a/b");
  });

  it("treats regex characters in the home literally", () => {
    expect(scrubHomeDir("/srv/a.b+c/x /srv/aXb+c/x", "/srv/a.b+c")).toBe("~/x /srv/aXb+c/x");
  });
});

describe("formatLogBytes", () => {
  it("reads as a person would", () => {
    expect(formatLogBytes(0)).toBe("0 B");
    expect(formatLogBytes(512)).toBe("512 B");
    expect(formatLogBytes(2048)).toBe("2 KB");
    expect(formatLogBytes(3 * 1024 * 1024)).toBe("3.0 MB");
    expect(formatLogBytes(50 * 1024 * 1024)).toBe("50 MB");
    expect(formatLogBytes(Number.NaN)).toBe("0 B");
  });
});

describe("logFilesNotices", () => {
  it("is silent for a healthy report", () => {
    expect(logFilesNotices(logs())).toEqual([]);
  });

  it("says when the size cap shortened the record, when degraded, and prune errors", () => {
    const notices = logFilesNotices(
      logs({
        capped_short: true,
        degraded: "could not list the directory",
        last_prune: {
          at_utc: "x",
          removed_files: 0,
          removed_bytes: 0,
          errors: ["a.log: busy", "b.log: busy", "c.log: busy", "d.log: busy"],
        },
      }),
    );
    const text = notices.map((n) => n.text).join("\n");
    expect(text).toContain("incomplete: could not list the directory");
    expect(text).toContain("covers less than the full 7-day window");
    expect(text).toContain("couldn't remove 4 files");
    expect(text).toContain("(and 1 more)");
    expect(notices.every((n) => n.tone === "warn")).toBe(true);
  });

  it("states that a build with no log directory keeps none", () => {
    expect(logFilesNotices(logs({ dir: "", dir_display: "" }))[0].text).toContain(
      "keeps no durable log",
    );
  });
});

describe("retentionLabel", () => {
  it("names days and the cap, and still answers before the report loads", () => {
    expect(retentionLabel(logs())).toBe("Kept for 7 days, up to 50 MB.");
    expect(retentionLabel(null)).toBe("Kept for 7 days.");
  });
});

describe("buildIssueReport", () => {
  const base = {
    version: "0.0.9",
    os: "macos",
    userAgent: "Mozilla/5.0",
    generatedAt: new Date("2026-11-28T12:00:00Z"),
  };

  it("leads with the environment header and scrubs the home directory everywhere", () => {
    const text = buildIssueReport({
      ...base,
      logs: logs(),
      report:
        "Waylode diagnostics\n[x] ERROR (ipc)\n  failed to open /Users/ann/Code/secret-repo\nDurable backend log (1 line(s) from /Users/ann/Library/Logs/Waylode/waylode.log)",
    });
    expect(text.startsWith("Waylode issue report\n")).toBe(true);
    expect(text).toContain("App version: 0.0.9");
    expect(text).toContain("OS: macos");
    expect(text).toContain("Log folder: ~/Library/Logs/Waylode");
    expect(text).toContain("Log retention: Kept for 7 days, up to 50 MB.");
    expect(text).toContain("failed to open ~/Code/secret-repo");
    expect(text).not.toContain("/Users/ann");
    expect(text).toContain("local paths are shortened to ~");
  });

  it("says plainly when the log folder could not be read and only account-shaped paths could be shortened", () => {
    const text = buildIssueReport({
      ...base,
      logs: null,
      logsError: "no such command",
      report: "failed at /Users/ann/x",
    });
    expect(text).toContain("Log folder: unavailable (no such command)");
    expect(text).toContain("only account-shaped paths");
    expect(text).toContain("other local paths may still show");
    expect(text).not.toContain("/Users/ann/x");
    expect(text).toContain("failed at ~/x");
  });

  it("carries capped and detailed state into the header", () => {
    const text = buildIssueReport({
      ...base,
      logs: logs({ capped_short: true, detailed: true }),
      report: "r",
    });
    expect(text).toContain("Detailed logging: on");
    expect(text).toContain("Log note: The size cap");
  });
});
