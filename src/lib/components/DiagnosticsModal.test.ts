import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DiagnosticsModal, {
  classifyBackendDiagnostics,
  groupDomId,
  hiddenByFilterNotice,
  isCurrentBackendLoad,
  selectedDiagnosticEntries,
} from "./DiagnosticsModal.svelte";
import { diagnostics, formatDiagnosticReport, groupDiagnostics } from "../diagnostics/diagnostics";
import { withBackendLogSection } from "../diagnostics/report";

const logCommands = vi.hoisted(() => ({
  readLogFiles: vi.fn(),
  revealLogFolder: vi.fn(),
  setDetailedLogging: vi.fn(),
}));
vi.mock("../diagnostics/logFiles", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../diagnostics/logFiles")>()),
  ...logCommands,
}));

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "DiagnosticsModal.svelte"), "utf8");

describe("DiagnosticsModal", () => {
  it("renders nothing while closed", () => {
    const { body } = render(DiagnosticsModal, { props: { isOpen: false } });
    expect(body).not.toContain('role="dialog"');
  });

  it("keeps crash-only backend evidence reachable when the frontend ring is empty", () => {
    diagnostics.clear();
    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-label="Filter by severity"');
    expect(body).toContain("No frontend diagnostics recorded");
    expect(body).toContain("Loading backend diagnostics");
    expect(body).toContain("Review local paths and command output before sharing");
    expect(body).toContain("Clear frontend");
    // The frontend can be empty immediately after a backend crash. Copy must
    // remain available so the durable log can still be exported after relaunch.
    expect(source).not.toContain(
      'onclick={copyReport} disabled={$diagnostics.length === 0}',
    );
    const copyLabel = body.indexOf("<span>Copy report</span>");
    const copyButton = body.lastIndexOf("<button", copyLabel);
    expect(copyLabel).toBeGreaterThan(copyButton);
    expect(body.slice(copyButton, copyLabel)).not.toContain("disabled");
  });

  it("lists recorded errors and warnings with source, time and repeat count", () => {
    diagnostics.clear();
    diagnostics.error("pane-crash", "graph blew up");
    diagnostics.error("repo", "clone failed");
    diagnostics.warn("console", "watch out");

    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).toContain("graph blew up");
    expect(body).toContain("clone failed");
    expect(body).toContain("watch out");
    expect(body).toContain("pane-crash");
    // Severity chips render the lowercase severity word in its status role.
    expect(body).toContain('text-micro font-semibold text-danger">error</span>');
    expect(body).toContain('text-micro font-semibold text-warn">warning</span>');
    // Header filter counts reflect occurrences per severity.
    expect(body).toContain('aria-label="Filter by severity"');
    expect(body).not.toContain("No frontend diagnostics recorded");
    diagnostics.clear();
  });

  it("qualifies a repeat count whose occurrences were not identical", () => {
    // Repeats group by fingerprint, so a bare count would present N
    // occurrences as N verbatim copies of the one message shown.
    diagnostics.clear();
    diagnostics.error("coverage", "no tests ran in 17.30s");
    diagnostics.error("coverage", "no tests ran in 17.00s");

    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).toContain("differing");
    expect(body).toContain("17.00s");
    expect(body).not.toContain("17.30s");
    diagnostics.clear();
  });

  it("leaves an identical repeat count unqualified", () => {
    diagnostics.clear();
    diagnostics.error("repo", "clone failed");
    diagnostics.error("repo", "clone failed");

    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).not.toContain("differing");
    diagnostics.clear();
  });
});

describe("DiagnosticsModal grouping", () => {
  it("renders interleaved repeats as one group card with a count and a disclosure", () => {
    diagnostics.clear();
    diagnostics.error("repo", "Cannot read properties of undefined (reading 'invoke')");
    diagnostics.error("pane-crash", "graph blew up");
    diagnostics.error("repo", "Cannot read properties of undefined (reading 'invoke')");
    diagnostics.error("pane-crash", "graph blew up");
    diagnostics.error("repo", "Cannot read properties of undefined (reading 'invoke')");

    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body.split("Cannot read properties of undefined").length - 1).toBe(1);
    expect(body.split("graph blew up").length - 1).toBe(1);
    expect(body).toContain("×3");
    expect(body).toContain("×2");
    // The grouped card is a disclosure, closed until asked for.
    expect(body).toMatch(/<button[^>]*aria-expanded="false"[^>]*aria-controls="diagnostic-occurrences-/);
    expect(body).not.toContain('aria-label="Occurrences"');
    diagnostics.clear();
  });

  it("gives a lone occurrence a plain card with no disclosure", () => {
    diagnostics.clear();
    diagnostics.error("repo", "clone failed");

    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).toContain("clone failed");
    expect(body).not.toContain("aria-expanded");
    diagnostics.clear();
  });

  it("wires the disclosure to its occurrence list from the template", () => {
    expect(source).toContain("aria-expanded={open}");
    expect(source).toContain("groupDiagnostics(");
    expect(source).toContain("{#each group.entries as entry (entry.id)}");
  });

  it("derives a DOM-safe id from a group key", () => {
    expect(groupDomId("error\u0000repo\u0000\u0000\u0000a b")).toMatch(/^[0-9a-z]+$/);
    expect(groupDomId("a")).not.toBe(groupDomId("b"));
  });
});

describe("withBackendLogSection", () => {
  it("returns the report unchanged when there is no backend log", () => {
    // Missing command / IPC failure must degrade to byte-identical output.
    expect(withBackendLogSection("GitPulse diagnostics — nothing recorded", [])).toBe(
      "GitPulse diagnostics — nothing recorded",
    );
  });

  it("appends the backend tail newest-last under a counted header", () => {
    const out = withBackendLogSection("report body", ["newest line", "older line"]);
    expect(out).toBe("report body\n\nBackend log (last 2)\n  newest line\n  older line");
    expect(out.indexOf("newest line")).toBeLessThan(out.indexOf("older line"));
  });
});

describe("DiagnosticsModal backend log context", () => {
  const persisted = (
    path: string,
    lines: string[] = [],
    degraded: string | null = null,
  ) => ({ path, lines, degraded });

  it("loads both backend sources together while the modal is open", () => {
    const load = source.indexOf("async function loadBackendContext");
    const memory = source.indexOf('"cmd_diagnostic_log_tail"', load);
    const durable = source.indexOf('"cmd_diagnostic_persisted_log"', load);
    const effect = source.indexOf("$effect(() =>", load);
    const copy = source.indexOf("async function copyReport", load);

    expect(load).toBeGreaterThan(-1);
    expect(source.slice(load, effect)).toContain("Promise.allSettled");
    expect(memory).toBeGreaterThan(load);
    expect(durable).toBeGreaterThan(memory);
    expect(effect).toBeGreaterThan(durable);
    expect(source.slice(effect, copy)).toContain("void beginBackendLoad()");
  });

  it("classifies healthy, empty, degraded and wholly unavailable reads distinctly", () => {
    expect(classifyBackendDiagnostics(null, ["current"], persisted("/logs/app.log"))).toBe(
      "healthy",
    );
    expect(classifyBackendDiagnostics(null, [], persisted("/logs/app.log"))).toBe("empty");
    expect(
      classifyBackendDiagnostics(null, [], persisted("/logs/app.log", [], "write failed")),
    ).toBe("degraded");
    expect(
      classifyBackendDiagnostics("memory IPC failed", [], persisted("", [], "read failed")),
    ).toBe("unavailable");
  });

  it("rejects a response from an earlier opening or a closed dialog", () => {
    expect(isCurrentBackendLoad(4, 4, true)).toBe(true);
    expect(isCurrentBackendLoad(3, 4, true)).toBe(false);
    expect(isCurrentBackendLoad(4, 4, false)).toBe(false);
    expect(source).toContain(
      "isCurrentBackendLoad(generation, backendLoadGeneration, isOpen)",
    );
  });

  it("states every backend condition and keeps the durable section in copied reports", () => {
    for (const label of [
      "Loading backend diagnostics",
      "Backend diagnostics healthy",
      "Backend diagnostics degraded",
      "Backend diagnostics unavailable",
      "Backend diagnostics empty",
    ]) {
      expect(source).toContain(label);
    }
    expect(source).toContain("withPersistedLogSection");
    expect(source).toContain("Backend memory log — unavailable");
  });

  it("bounds the whole dialog and lets only its content region scroll", () => {
    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });
    expect(body).toContain("max-w-4xl");
    expect(body).not.toContain("max-w-xl");
    expect(source).toContain("max-h-[calc(100vh-2rem)] min-h-0");
    expect(source).toContain("min-h-0 flex-1 overflow-y-auto");
  });

  it("announces only the concise backend status instead of every log update", () => {
    const backendSection = source.slice(
      source.indexOf('aria-label="Backend diagnostics"'),
      source.indexOf("Frontend diagnostics"),
    );
    const sectionOpeningTag = backendSection.slice(0, backendSection.indexOf(">"));

    expect(sectionOpeningTag).not.toContain("aria-live=");
    expect(backendSection).toContain('role="status"');
    expect(backendSection).toContain('aria-live="polite"');
    expect(backendSection.indexOf('aria-live="polite"')).toBeLessThan(
      backendSection.indexOf("backendStatusLabel(backendStatus)"),
    );
  });
});

describe("DiagnosticsModal empty state under a severity filter", () => {
  it("says entries are hidden by the filter instead of claiming nothing was recorded", () => {
    // One warning in the ring, filter = errors: the list is empty but the ring is not.
    expect(hiddenByFilterNotice("error", 1)).toBe(
      "No errors recorded. 1 other entry hidden by this filter.",
    );
    expect(hiddenByFilterNotice("warning", 3)).toBe(
      "No warnings recorded. 3 other entries hidden by this filter.",
    );
  });

  it("keeps the plain empty text for a genuinely empty ring or no filter", () => {
    expect(hiddenByFilterNotice("error", 0)).toBeNull();
    expect(hiddenByFilterNotice("warning", 0)).toBeNull();
    expect(hiddenByFilterNotice("all", 4)).toBeNull();
  });

  it("offers Show all, which resets the filter, only on the filtered-out branch", () => {
    expect(source).toContain("{#if hiddenNotice}");
    expect(source).toContain('onclick={() => (filter = "all")}');
    // The unfiltered empty ring still renders the original sentence.
    diagnostics.clear();
    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });
    expect(body).toContain("No frontend diagnostics recorded.");
    // "Show all only" is the filter button's own tooltip; the button is the label.
    expect(body).not.toMatch(/Show all\s*<\/button>/);
  });
});

describe("DiagnosticsModal selective copying", () => {
  it("collects entries only for selected groups and formats only those entries", () => {
    const groups = groupDiagnostics([
      { id: 1, at: 1000, severity: "error", source: "repo", message: "clone failed", count: 1 },
      { id: 2, at: 2000, severity: "warning", source: "console", message: "slow tick", count: 1 },
      { id: 3, at: 3000, severity: "error", source: "pane-crash", message: "graph blew up", count: 1 },
    ]);
    const crashGroup = groups.find((g) => g.source === "pane-crash")!;
    const cloneGroup = groups.find((g) => g.source === "repo")!;

    const picked = selectedDiagnosticEntries(groups, {
      [crashGroup.key]: true,
      [cloneGroup.key]: false,
      unknown: true,
    });
    expect(picked.map((entry) => entry.id)).toEqual([3]);

    const report = formatDiagnosticReport(picked, new Date("2026-01-01T00:00:00Z"), "1.99.0");
    expect(report).toContain("1 error(s), 0 warning(s), 1 distinct");
    expect(report).toContain("graph blew up");
    expect(report).not.toContain("clone failed");
    expect(report).not.toContain("slow tick");
  });

  it("renders selection checkboxes and per-diagnostic copy buttons when entries exist", () => {
    diagnostics.clear();
    diagnostics.error("repo", "clone failed");
    diagnostics.warn("console", "watch out");

    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).toContain('aria-label="Select all visible diagnostics"');
    expect(body).toContain('aria-label="Select error from repo"');
    expect(body).toContain('aria-label="Select warning from console"');
    expect(body).toContain('aria-label="Copy error from repo"');
    expect(body).toContain('aria-label="Copy warning from console"');
    diagnostics.clear();
  });

  it("hides selection controls when no visible diagnostics exist", () => {
    diagnostics.clear();
    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });

    expect(body).not.toContain('aria-label="Select all visible diagnostics"');
    expect(body).not.toContain("Copy only this diagnostic");
    expect(body).toContain("<span>Copy report</span>");
  });

  it("wires Copy selected and per-group copy to formatDiagnosticReport without backend logs", () => {
    expect(source).toContain("selectedDiagnosticEntries(visibleGroups, selected)");
    expect(source).toContain("`Copy selected (${selectedGroups.length})`");
    expect(source).toContain('"Copy full report"');
    expect(source).toContain("formatDiagnosticReport(entriesToCopy, new Date(), APP_VERSION)");
    expect(source).toContain("formatDiagnosticReport(group.entries, new Date(), APP_VERSION)");
  });
});

describe("DiagnosticsModal log files section", () => {
  it("is a collapsed disclosure that reads nothing until it is opened", () => {
    diagnostics.clear();
    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });
    const start = body.indexOf("data-log-files");
    expect(start).toBeGreaterThan(-1);
    const tag = body.slice(body.lastIndexOf("<details", start), body.indexOf(">", start) + 1);
    expect(tag).not.toMatch(/\sopen[\s=>]/);
    expect(body).toContain(">Log files</summary>");
    expect(logCommands.readLogFiles).not.toHaveBeenCalled();
    expect(logCommands.revealLogFolder).not.toHaveBeenCalled();
    expect(logCommands.setDetailedLogging).not.toHaveBeenCalled();
  });

  it("offers every log action by name, and the detailed switch says it lasts until restart", () => {
    const { body } = render(DiagnosticsModal, { props: { isOpen: true } });
    for (const label of ["Open logs folder", "Copy folder path", "Copy recent log", "Report an issue"]) {
      expect(body).toContain(`<span>${label}</span>`);
    }
    // The switch only renders once the report has loaded; its wording is fixed in the template.
    expect(source).toContain('label="Detailed logging until restart"');
  });

  it("opens the issue page through the caller's callback, never a URL of its own", () => {
    expect(source).toContain("onReportIssue?.()");
    expect(source).not.toContain("issues/new");
    expect(source).not.toContain("https://");
  });

  it("loads on toggle and resets when the dialog closes", () => {
    expect(source).toContain("ontoggle={onLogsToggle}");
    expect(source).toContain("if (logsOpen && !logFiles && !logFilesLoading) void loadLogFiles();");
    expect(source).toMatch(/logsOpen = false;\s+logFiles = null;/);
  });
});

describe("DiagnosticsModal clipboard home-path scrubbing", () => {
  function extractFunction(name: string): string {
    const start = source.indexOf(`async function ${name}(`);
    expect(start, `${name} must exist in DiagnosticsModal.svelte`).toBeGreaterThan(-1);
    const next = source.indexOf("\n  async function ", start + 1);
    const nextSync = source.indexOf("\n  function ", start + 1);
    const ends = [next, nextSync].filter((idx) => idx > start);
    const end = ends.length > 0 ? Math.min(...ends) : source.length;
    return source.slice(start, end);
  }

  it("scrubs home directory paths in copyReport, copySelected, and copyGroup without eagerly reading log files", () => {
    const copyReportBody = extractFunction("copyReport");
    expect(copyReportBody).toContain('copyText(scrubHomeDir(assembleReport(), logFiles?.home_dir ?? ""))');
    expect(copyReportBody).not.toContain("readLogFiles(");

    const copySelectedBody = extractFunction("copySelected");
    expect(copySelectedBody).toContain('copyText(scrubHomeDir(report, logFiles?.home_dir ?? ""))');
    expect(copySelectedBody).not.toContain("readLogFiles(");

    const copyGroupBody = extractFunction("copyGroup");
    expect(copyGroupBody).toContain('copyText(scrubHomeDir(report, logFiles?.home_dir ?? ""))');
    expect(copyGroupBody).not.toContain("readLogFiles(");
  });

  it("still scrubs account-shaped home paths when logFiles has not been loaded yet", async () => {
    const { scrubHomeDir } = await import("../diagnostics/logReport");
    const sample = [
      "macOS: /Users/alice/dev/private-repo",
      "Linux: /home/bob/work/secret-project",
      "Windows: C:\\Users\\carol\\repos\\internal",
    ].join("\n");
    const scrubbed = scrubHomeDir(sample, "");
    expect(scrubbed).toContain("macOS: ~/dev/private-repo");
    expect(scrubbed).toContain("Linux: ~/work/secret-project");
    expect(scrubbed).toContain("Windows: ~\\repos\\internal");
    expect(scrubbed).not.toContain("alice");
    expect(scrubbed).not.toContain("bob");
    expect(scrubbed).not.toContain("carol");
  });
});
