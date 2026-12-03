import { describe, expect, it, vi } from "vitest";
import {
  MAX_BODY_BYTES,
  MAX_ISSUE_URL_CHARS,
  MAX_REPORT_LOG_BYTES,
  MAX_TITLE_CHARS,
  URL_TRUNCATION_NOTE,
  buildIssueUrl,
  buildReport,
  issueTitle,
  cleanTitle,
  defaultTitle,
  outgoingText,
  loadPendingCrash,
  logsSection,
  openInBrowser,
  payloadProblem,
  postPayload,
  postToUpstream,
  resolveCrash,
  sanitizeForIssue,
  truncateCodePoints,
  truncateUtf8,
  utf8Length,
  withLogs,
  type CrashDeps,
  type CrashMarker,
  type CrashReportView,
} from "./crashReport";
import { REPOSITORY_URL } from "../updates/updateCheck";

function marker(overrides: Partial<CrashMarker> = {}): CrashMarker {
  return {
    schema: 1,
    kind: "panic",
    session_id: "100-1700000000",
    version: "0.2.0-beta.1",
    channel: "beta",
    build: "release",
    os: "macos",
    arch: "aarch64",
    at_secs: 1_700_000_000,
    message: "index out of bounds: the len is 3 but the index is 7",
    location: "src/graph/lanes.rs:210:17",
    backtrace: ["   0: waylode_lib::graph::lanes::assign", "             at /Users/ann/work/src/lanes.rs:210"],
    ...overrides,
  };
}

function view(overrides: Partial<CrashReportView> = {}): CrashReportView {
  return {
    marker: marker(),
    signature: "00000000000000aa",
    home_dir: "/Users/ann",
    log_tail: ["2026-01-01T00:00:00Z INFO [git] opened /Users/ann/repo", "2026-01-01T00:00:01Z ERROR [x] boom"],
    log_note: null,
    ...overrides,
  };
}

type Mocked = { [K in keyof CrashDeps]: ReturnType<typeof vi.fn> };

function deps(overrides: Partial<Mocked> = {}): Mocked {
  return {
    pending: vi.fn().mockResolvedValue(null),
    resolve: vi.fn().mockResolvedValue(undefined),
    post: vi.fn().mockResolvedValue("https://github.com/bharathvbcr/GitPulse/issues/1"),
    copy: vi.fn().mockResolvedValue(true),
    open: vi.fn().mockResolvedValue(undefined),
    ...overrides,
  };
}

describe("sanitizing for an issue", () => {
  it("drops control characters, invisible format characters and lone surrogates, keeps layout", () => {
    const dirty = "a\u0000b\u001bc\u202Ed\u200Be\uD800f\uDC00g\tline\r\nnext";
    expect(sanitizeForIssue(dirty)).toBe("abcde\uFFFDf\uFFFDg\tline\r\nnext");
  });

  it("truncates by code point, never inside a surrogate pair", () => {
    const crabs = "🦀".repeat(10);
    for (let n = 0; n <= 12; n += 1) {
      const cut = truncateCodePoints(crabs, n);
      expect([...cut].length).toBe(Math.min(n, 10));
      expect(() => encodeURIComponent(cut)).not.toThrow();
    }
    expect(truncateCodePoints("abc", -1)).toBe("");
  });

  it("truncates to a UTF-8 byte budget on a character boundary", () => {
    for (const unit of ["é", "日", "🦀", "a"]) {
      for (const budget of [0, 1, 2, 3, 4, 5, 7, 100]) {
        const cut = truncateUtf8(unit.repeat(200), budget);
        expect(utf8Length(cut)).toBeLessThanOrEqual(budget);
        expect(() => encodeURIComponent(cut)).not.toThrow();
      }
    }
    expect(truncateUtf8("short", 1000)).toBe("short");
  });
});

describe("the issue title", () => {
  it("is one bounded line with the template's prefix", () => {
    const title = issueTitle(marker({ message: "first line\nsecond line\u0000" }));
    expect(title).toBe("bug: Waylode quit unexpectedly: first line");
    expect(title).not.toMatch(/[\n\r]/);
  });

  it("is cut on a code point and says it was cut", () => {
    const title = issueTitle(marker({ message: "🦀".repeat(500) }));
    expect([...title].length).toBeLessThanOrEqual(MAX_TITLE_CHARS + 1);
    expect(title.endsWith("…")).toBe(true);
    expect(() => encodeURIComponent(title)).not.toThrow();
  });

  it("does not put a message in the title of a window crash or an unclean exit", () => {
    expect(issueTitle(marker({ kind: "web_content", message: "secret-ish" }))).toBe("bug: Waylode's window crashed");
    expect(issueTitle(marker({ kind: "unclean_exit", message: "x" }))).toBe("bug: Waylode did not shut down cleanly");
  });

  it("survives an empty message", () => {
    expect(issueTitle(marker({ message: "" }))).toBe("bug: Waylode quit unexpectedly");
  });
});

describe("the report", () => {
  it("shows the build that crashed, the panic, a trimmed backtrace and no home folder", () => {
    const text = buildReport(view(), { includeLogs: false });
    expect(text).toContain("Version: v0.2.0-beta.1 (beta, release build)");
    expect(text).toContain("OS: macos aarch64");
    expect(text).toContain("index out of bounds");
    expect(text).toContain("src/graph/lanes.rs:210:17");
    expect(text).toContain("assign");
    expect(text).not.toContain("/Users/ann");
    expect(text).toContain("~/work/src/lanes.rs:210");
    expect(text).not.toContain("Recent log");
  });

  it("adds logs only when asked, scrubbed, and states how many lines", () => {
    const text = buildReport(view(), { includeLogs: true });
    expect(text).toContain("Recent log (2 lines from the crashed session, redacted)");
    expect(text).toContain("opened ~/repo");
    expect(text).not.toContain("/Users/ann");
  });

  it("fences content that itself contains backticks with a longer fence", () => {
    const tick = "`";
    const text = buildReport(view({ marker: marker({ message: tick.repeat(3) + " closes a fence " + tick.repeat(3) }) }), { includeLogs: false });
    expect(text).toContain("\n" + tick.repeat(4) + "\n");
  });

  it("an unclean exit carries no backtrace section", () => {
    const text = buildReport(view({ marker: marker({ kind: "unclean_exit", message: "ended without the normal quit path", location: "", backtrace: [] }) }), {
      includeLogs: false,
    });
    expect(text).not.toContain("Backtrace");
    expect(text).toContain("Session started");
  });

  it("is bounded for a huge payload and never splits a character", () => {
    const huge = view({ marker: marker({ message: "日".repeat(200_000), backtrace: Array.from({ length: 5000 }, () => "é".repeat(500)) }) });
    const text = buildReport(huge, { includeLogs: true });
    expect(utf8Length(text)).toBeLessThanOrEqual(MAX_BODY_BYTES);
    expect(() => encodeURIComponent(text)).not.toThrow();
  });

  it("bounds the log section by lines and bytes, keeping the newest", () => {
    const lines = Array.from({ length: 1000 }, (_, i) => `line ${i} ${"x".repeat(100)}`);
    const section = logsSection(view({ log_tail: lines }));
    expect(section).toContain("line 999");
    expect(section).not.toContain("line 700 ");
    expect(utf8Length(section)).toBeLessThan(MAX_REPORT_LOG_BYTES + 400);
    expect(logsSection(view({ log_tail: [], log_note: "No log lines from that session were found." }))).toContain("(none)");
  });

  it("scrubs a Windows home folder in either separator", () => {
    const text = buildReport(
      view({ home_dir: "C:\\Users\\ann", marker: marker({ backtrace: ["at C:\\Users\\ann\\src\\a.rs", "at C:/Users/ann/src/b.rs"] }) }),
      { includeLogs: false },
    );
    expect(text).not.toMatch(/Users[\\/]ann/);
  });
});

describe("the recent-logs checkbox", () => {
  it("adds and removes exactly the log section and keeps the person's edits", () => {
    const v = view();
    const base = buildReport(v, { includeLogs: false }) + "\n\nMy note: it happened while switching branches.";
    const withIt = withLogs(base, v, true);
    expect(withIt).toContain("Recent log");
    expect(withIt).toContain("My note: it happened while switching branches.");
    expect(withLogs(withIt, v, true)).toBe(withIt);
    expect(withLogs(withIt, v, false)).toBe(base);
  });

  it("leaves text alone when the person edited the log section itself", () => {
    const v = view();
    const edited = withLogs(buildReport(v, { includeLogs: false }), v, true).replace("boom", "changed");
    expect(withLogs(edited, v, false)).toBe(edited);
  });
});

describe("the prefilled issue link", () => {
  it("targets the project's new-issue page with the bug form and its documented field ids", () => {
    const { url, truncated } = buildIssueUrl(marker(), issueTitle(marker()), "short report");
    expect(truncated).toBe(false);
    expect(url.startsWith(`${REPOSITORY_URL}/issues/new?template=bug_report.yml&title=`)).toBe(true);
    const params = new URL(url).searchParams;
    expect([...params.keys()]).toEqual(["template", "title", "what-happened", "reproduction", "version", "diagnostics"]);
    expect(params.get("version")).toBe("0.2.0-beta.1");
    expect(params.get("diagnostics")).toBe("short report");
    expect(params.has("labels")).toBe(false);
  });

  it("fits the budget for any size, cutting at a character boundary and saying so", () => {
    for (const unit of ["é", "日", "🦀", "a", "&=% "]) {
      for (const size of [10, 2000, 100_000]) {
        const { url, truncated } = buildIssueUrl(marker(), issueTitle(marker()), unit.repeat(size));
        expect(url.length).toBeLessThanOrEqual(MAX_ISSUE_URL_CHARS);
        const diagnostics = new URL(url).searchParams.get("diagnostics") ?? "";
        expect(() => decodeURIComponent(url.slice(url.indexOf("?")))).not.toThrow();
        if (truncated) expect(diagnostics.endsWith(URL_TRUNCATION_NOTE)).toBe(true);
        else expect(diagnostics).toBe(unit.repeat(size));
      }
    }
  });

  it("cuts on every budget boundary around an astral character without throwing", () => {
    const report = "x" + "🦀".repeat(3000);
    for (let budget = 700; budget < 760; budget += 1) {
      const { url } = buildIssueUrl(marker(), issueTitle(marker()), report, budget);
      expect(url.length).toBeLessThanOrEqual(budget);
    }
  });

  it("drops the report entirely, still reporting the cut, when even the fixed part does not fit", () => {
    const { url, truncated } = buildIssueUrl(marker(), issueTitle(marker()), "report", 100);
    expect(truncated).toBe(true);
    expect(new URL(url).searchParams.get("diagnostics")).toBe("");
  });

  it("sends nothing derived from a lone surrogate or control character", () => {
    const { url } = buildIssueUrl(marker(), issueTitle(marker()), "a\uD800b\u0000c");
    expect(new URL(url).searchParams.get("diagnostics")).toBe("a\uFFFDbc");
  });
});

describe("the posted payload", () => {
  it("is what the confirmation shows: a single-line title and a sanitized body", () => {
    const payload = postPayload(view(), issueTitle(marker()), "body\u0000 with \u202E bidi");
    expect(payload.title).toBe(issueTitle(marker()));
    expect(payload.body).toBe("body with  bidi");
    expect(payloadProblem(payload)).toBeNull();
  });

  it("names what the backend would refuse", () => {
    expect(payloadProblem({ title: "", body: "x" })).toMatch(/title is empty/);
    expect(payloadProblem({ title: "a\nb", body: "x" })).toMatch(/line break/);
    expect(payloadProblem({ title: "t", body: "" })).toMatch(/empty/);
    expect(payloadProblem({ title: "t", body: "x".repeat(64 * 1024 + 1) })).toMatch(/64 KiB/);
    expect(payloadProblem({ title: "t", body: "a\u0000b" })).toMatch(/control/);
    expect(payloadProblem({ title: "t", body: "a\u202Eb" })).toMatch(/text-direction/);
    expect(payloadProblem({ title: "x".repeat(257), body: "x" })).toMatch(/256/);
  });
});

describe("the actions", () => {
  it("asks the backend for nothing when the offer is off", async () => {
    const d = deps();
    expect(await loadPendingCrash(d as CrashDeps, false)).toBeNull();
    expect(d.pending).not.toHaveBeenCalled();
    d.pending.mockResolvedValueOnce(view());
    expect((await loadPendingCrash(d as CrashDeps, true))?.signature).toBe("00000000000000aa");
  });

  it("don't-ask-again resolves with the flag and the shown signature", async () => {
    const d = deps();
    await resolveCrash(d as CrashDeps, view(), true);
    expect(d.resolve).toHaveBeenCalledWith({ signature: "00000000000000aa", dontAskAgain: true });
  });

  it("open in browser copies the whole report, opens the form, then forgets the crash, in that order", async () => {
    const order: string[] = [];
    const d = deps({
      copy: vi.fn(async () => (order.push("copy"), true)),
      open: vi.fn(async () => void order.push("open")),
      resolve: vi.fn(async () => void order.push("resolve")),
    });
    const text = "x".repeat(20_000);
    const outcome = await openInBrowser(d as CrashDeps, view(), "T", text);
    expect(order).toEqual(["copy", "open", "resolve"]);
    expect(d.copy).toHaveBeenCalledWith(text);
    expect(d.resolve).toHaveBeenCalledWith({ signature: "00000000000000aa", dontAskAgain: false });
    expect(outcome).toEqual({ copied: true, truncated: true });
    expect(d.open.mock.calls[0][0] as string).toMatch(/^https:\/\/github\.com\/bharathvbcr\/GitPulse\/issues\/new\?/);
  });

  it("a browser that will not open leaves the crash pending", async () => {
    const d = deps({ open: vi.fn().mockRejectedValue(new Error("no browser")) });
    await expect(openInBrowser(d as CrashDeps, view(), "T", "report")).rejects.toThrow("no browser");
    expect(d.resolve).not.toHaveBeenCalled();
  });

  it("an unavailable clipboard is reported, not hidden", async () => {
    const d = deps({ copy: vi.fn().mockResolvedValue(false) });
    expect((await openInBrowser(d as CrashDeps, view(), "T", "report")).copied).toBe(false);
  });

  it("posting sends the confirmed title and body and the signature, nothing else", async () => {
    const d = deps();
    const url = await postToUpstream(d as CrashDeps, view(), defaultTitle(view()), "the report");
    expect(url).toMatch(/issues\/1$/);
    expect(d.post).toHaveBeenCalledWith({
      signature: "00000000000000aa",
      title: "bug: Waylode quit unexpectedly: index out of bounds: the len is 3 but the index is 7",
      body: "the report",
    });
  });

  it("refuses to post a payload the backend would refuse, without calling it", async () => {
    const d = deps();
    await expect(postToUpstream(d as CrashDeps, view(), "T", "   ")).rejects.toThrow(/empty/);
    expect(d.post).not.toHaveBeenCalled();
  });

  it("propagates a failed post so the dialog can show it", async () => {
    const d = deps({ post: vi.fn().mockRejectedValue(new Error("gh is not signed in")) });
    await expect(postToUpstream(d as CrashDeps, view(), "T", "report")).rejects.toThrow("gh is not signed in");
  });
});

describe("what the person edits is what leaves, scrubbed once more", () => {
  const token = "ghp_" + "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

  it("the edited title, not the generated one, reaches the post and the link", async () => {
    const d = deps();
    await postToUpstream(d as CrashDeps, view(), "Crash when opening my repo", "report");
    expect(d.post.mock.calls[0][0].title).toBe("Crash when opening my repo");
    const { url } = buildIssueUrl(marker(), "Crash when opening my repo", "report");
    expect(new URL(url).searchParams.get("title")).toBe("Crash when opening my repo");
  });

  it("a title is one clean bounded line with the home folder and credentials removed", () => {
    expect(cleanTitle("a\n b\u0000\u202E c", "/Users/ann")).toBe("a b c");
    expect(cleanTitle("crash in /Users/ann/secret-project", "/Users/ann")).toBe("crash in ~/secret-project");
    expect(cleanTitle("failed with " + token, "/Users/ann")).not.toContain(token);
    const long = cleanTitle("🦀".repeat(500), "/Users/ann");
    expect([...long].length).toBeLessThanOrEqual(121);
    expect(long.endsWith("…")).toBe(true);
    expect(cleanTitle("   ", "/Users/ann")).toBe("");
  });

  it("a blank edited title is refused before anything runs", async () => {
    const d = deps();
    await expect(postToUpstream(d as CrashDeps, view(), "  \n ", "report")).rejects.toThrow(/title is empty/);
    expect(d.post).not.toHaveBeenCalled();
  });

  it("a credential typed or pasted into the report never reaches the clipboard, the link or the post", async () => {
    const d = deps();
    const text = "my note, token is " + token;
    expect(outgoingText(text)).not.toContain(token);
    await postToUpstream(d as CrashDeps, view(), "T", text);
    expect(d.post.mock.calls[0][0].body).not.toContain(token);
    await openInBrowser(d as CrashDeps, view(), "T", text);
    expect(d.copy.mock.calls[0][0]).not.toContain(token);
    expect(decodeURIComponent(d.open.mock.calls[0][0] as string)).not.toContain(token);
  });

  it("the default title is the generated one with the home folder scrubbed", () => {
    const v = view({ marker: marker({ message: "cannot open /Users/ann/repo" }) });
    expect(defaultTitle(v)).toBe("bug: Waylode quit unexpectedly: cannot open ~/repo");
  });
});
