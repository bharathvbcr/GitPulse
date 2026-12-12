import { describe, expect, it } from "vitest";
import type { DocRenameOutcome } from "./client";
import {
  brokenLinksHonesty,
  brokenLinksSection,
  docsRenameHonesty,
  docsHitsStale,
  docsSearchHonesty,
  docsSearchPrompt,
  docsStatusHonesty,
} from "./docsHonesty";

describe("docsStatusHonesty", () => {
  it("does not mislabel every budget cap as a file-count overflow", () => {
    const line = docsStatusHonesty({
      noteCount: 32,
      truncated: true,
      skippedOversized: 0,
      skippedUnreadable: 0,
      notScanned: 0,
    });
    expect(line).toContain("resource limit");
    expect(line).not.toContain("file list exceeded");
  });
  it("returns null when the vault is complete", () => {
    expect(
      docsStatusHonesty({
        noteCount: 4,
        truncated: false,
        skippedOversized: 0,
        skippedUnreadable: 0,
        notScanned: 0,
      }),
    ).toBeNull();
  });

  it("names vault caps and skips", () => {
    const line = docsStatusHonesty({
      noteCount: 5000,
      truncated: true,
      skippedOversized: 2,
      skippedUnreadable: 1,
      notScanned: 1,
    });
    expect(line).toContain("Vault capped");
    expect(line).toContain("5000");
    expect(line).toContain("not the whole docs set");
    expect(line).toContain("2 oversized");
    expect(line).toContain("1 unreadable");
  });
});

describe("docsRenameHonesty", () => {
  const scan = {
    noteCount: 2,
    truncated: false,
    skippedOversized: 0,
    skippedUnreadable: 0,
    notScanned: 0,
  };
  const clean: DocRenameOutcome = {
    from: "a.md",
    to: "b.md",
    rewrittenPaths: ["c.md"],
    linksRewritten: 1,
    complete: true,
    skippedConflict: [],
    failed: [],
    leftBroken: [],
    scan,
  };

  it("says nothing about a rename that covered everything", () => {
    expect(docsRenameHonesty(clean)).toBeNull();
    expect(docsRenameHonesty(null)).toBeNull();
  });

  it("says how many notes were not scanned", () => {
    const line = docsRenameHonesty({ ...clean, scan: { ...scan, truncated: true, notScanned: 3 } });
    expect(line).toContain("3 notes were not scanned");
  });

  it("states that links to notes named with #, ? or % are not checked", () => {
    const line = docsRenameHonesty({ ...clean, scan: { ...scan, notScanned: 1 } });
    expect(line).toContain("Not covered");
    expect(line).toContain("#, ? or %");
  });

  it("names conflicts, failures and links left behind, and says the rename is incomplete", () => {
    const line = docsRenameHonesty({
      ...clean,
      complete: false,
      skippedConflict: ["docs/Guide.md"],
      failed: [{ path: "docs/B.md", error: "disk full" }],
      leftBroken: [{ source: "docs/Ref.md", target: "Roadmap.md" }],
    });
    expect(line).toContain("incomplete");
    expect(line).toContain("1 note(s) rewritten");
    expect(line).toContain("docs/Guide.md");
    expect(line).toContain("docs/B.md (disk full)");
    expect(line).toContain("docs/Ref.md -> Roadmap.md");
  });
});

describe("docsSearchHonesty", () => {
  it("flags a full limit page as incomplete", () => {
    const hits = Array.from({ length: 50 }, (_, i) => ({
      path: `n${i}.md`,
      title: "t",
      context: "c",
      line: 1,
      score: 1,
    }));
    expect(docsSearchHonesty(hits, 50)).toContain("limit 50");
  });

  it("stays quiet under the limit", () => {
    expect(
      docsSearchHonesty([{ path: "a.md", title: "a", context: "", line: 1, score: 1 }], 50),
    ).toBeNull();
  });
});

describe("docsRenameHonesty (adversarial)", () => {
  const scan = {
    noteCount: 2,
    truncated: false,
    skippedOversized: 0,
    skippedUnreadable: 0,
    notScanned: 0,
  };
  const base: DocRenameOutcome = {
    from: "a.md",
    to: "b.md",
    rewrittenPaths: [],
    linksRewritten: 0,
    complete: true,
    skippedConflict: [],
    failed: [],
    leftBroken: [],
    scan,
  };

  it("uses the singular for exactly one unscanned note", () => {
    const line = docsRenameHonesty({ ...base, scan: { ...scan, notScanned: 1 } });
    expect(line).toContain("1 note was not scanned");
  });

  it("keeps the line bounded when thousands of links are left behind", () => {
    const leftBroken = Array.from({ length: 5000 }, (_, i) => ({
      source: `notes/n${i}.md`,
      target: "old.md",
    }));
    const line = docsRenameHonesty({ ...base, leftBroken });
    expect(line).not.toBeNull();
    expect((line ?? "").length).toBeLessThan(2000);
    expect(line).toContain("5000");
  });

  it("shows the first five of each list, says how many more, and keeps the true count", () => {
    const names = Array.from({ length: 8 }, (_, i) => `docs/n${i}.md`);
    const line =
      docsRenameHonesty({
        ...base,
        complete: false,
        skippedConflict: names,
        failed: names.map((path) => ({ path, error: "e".repeat(500) })),
      }) ?? "";
    expect(line).toContain("8 note(s) changed during the rename");
    expect(line).toContain("docs/n4.md");
    expect(line).not.toContain("docs/n5.md");
    expect(line.match(/and 3 more/g)?.length).toBe(2);
    expect(line.length).toBeLessThan(2000);
  });

  it("names a failed rewrite even when the complete flag disagrees", () => {
    const line = docsRenameHonesty({
      ...base,
      complete: true,
      failed: [{ path: "x.md", error: "disk full" }],
    });
    expect(line).toContain("x.md");
  });
});

describe("docsSearchPrompt", () => {
  it("does not claim 'no hits' for a query that was never run", () => {
    expect(docsSearchPrompt("a", null, 0, false)).toBe("press-enter");
  });
  it("claims 'no hits' only for the query that actually came back empty", () => {
    expect(docsSearchPrompt("  foo ", "foo", 0, false)).toBe("none");
  });
  it("asks for Enter again when the query is edited after a search", () => {
    expect(docsSearchPrompt("foob", "foo", 3, false)).toBe("press-enter");
    expect(docsSearchPrompt("foob", "foo", 0, false)).toBe("press-enter");
  });
  it("says nothing while searching, for an empty query, or when hits are showing", () => {
    expect(docsSearchPrompt("foo", null, 0, true)).toBeNull();
    expect(docsSearchPrompt("   ", "foo", 0, false)).toBeNull();
    expect(docsSearchPrompt("foo", "foo", 2, false)).toBeNull();
  });
  it("never claims 'no hits' beside a search that failed", () => {
    // "zzz" came back empty once; searching it again then failed. The error is
    // showing, so the box must not also say the query has no hits.
    expect(docsSearchPrompt("zzz", "zzz", 0, false, true)).toBeNull();
    expect(docsSearchPrompt("zzzq", "zzz", 0, false, true)).toBeNull();
    expect(docsSearchPrompt("zzz", "zzz", 0, false, false)).toBe("none");
  });
});

describe("docsHitsStale", () => {
  it("is false when the hits answer the query in the box", () => {
    expect(docsHitsStale("alpha", "alpha", 2)).toBe(false);
    expect(docsHitsStale("  alpha ", "alpha", 2)).toBe(false);
  });
  it("is true once the query is edited away from the one the hits answer", () => {
    expect(docsHitsStale("alphab", "alpha", 2)).toBe(true);
    expect(docsHitsStale("", "alpha", 2)).toBe(true);
  });
  it("is true after a failed search for another query left the earlier hits up", () => {
    // searchedQuery only ever advances on success, so it still names "alpha".
    expect(docsHitsStale("boom", "alpha", 1)).toBe(true);
  });
  it("has nothing to label without hits or without a completed search", () => {
    expect(docsHitsStale("alphab", "alpha", 0)).toBe(false);
    expect(docsHitsStale("alpha", null, 3)).toBe(false);
  });
});

describe("brokenLinksSection", () => {
  const link = { source: "a.md", target: "b" };
  it("never reads a failed check as an empty vault", () => {
    expect(brokenLinksSection({ loading: false, error: "x", links: [] })).toBe("error");
  });
  it("loading wins over everything", () => {
    expect(brokenLinksSection({ loading: true, error: "x", links: [link] })).toBe("loading");
  });
  it("is empty only after a successful read with zero links", () => {
    expect(brokenLinksSection({ loading: false, error: null, links: [] })).toBe("empty");
  });
  it("lists links when the read succeeded", () => {
    expect(brokenLinksSection({ loading: false, error: null, links: [link] })).toBe("list");
  });
});

describe("brokenLinksHonesty", () => {
  it("caps the displayed list and says so", () => {
    const links = Array.from({ length: 5 }, (_, i) => ({
      source: `s${i}.md`,
      target: `t${i}`,
    }));
    const { shown, honesty } = brokenLinksHonesty(links, 3);
    expect(shown).toHaveLength(3);
    expect(honesty).toBe("Showing 3 of 5 broken links.");
  });
});

describe("docsRenameHonesty escaped-name limit (adversarial)", () => {
  const scan = {
    noteCount: 2,
    truncated: false,
    skippedOversized: 0,
    skippedUnreadable: 0,
    notScanned: 0,
  };
  const base: DocRenameOutcome = {
    from: "a.md",
    to: "b.md",
    rewrittenPaths: [],
    linksRewritten: 0,
    complete: true,
    skippedConflict: [],
    failed: [],
    leftBroken: [],
    scan,
  };
  const limit = "Not covered: links to notes whose names contain #, ? or % are not checked";

  it("is null, not just the limit, for a clean rename", () => {
    expect(docsRenameHonesty(base)).toBeNull();
  });

  it("appears exactly once at the end of every shown line", () => {
    const variants: DocRenameOutcome[] = [
      { ...base, scan: { ...scan, truncated: true, notScanned: 1 } },
      { ...base, scan: { ...scan, notScanned: 2 } },
      { ...base, leftBroken: [{ source: "x.md", target: "y.md" }] },
      { ...base, complete: false, failed: [{ path: "x.md", error: "e" }] },
      { ...base, complete: false, skippedConflict: ["x.md"] },
    ];
    for (const outcome of variants) {
      const line = docsRenameHonesty(outcome) ?? "";
      expect(line.endsWith(limit), line).toBe(true);
      expect(line.split(limit).length - 1).toBe(1);
    }
  });

  it("stays bounded with the limit appended to the worst case", () => {
    const names = Array.from({ length: 5000 }, (_, i) => `docs/n${i}.md`);
    const line =
      docsRenameHonesty({
        ...base,
        complete: false,
        skippedConflict: names,
        failed: names.map((path) => ({ path, error: "e".repeat(500) })),
        leftBroken: names.map((source) => ({ source, target: "old.md" })),
      }) ?? "";
    expect(line.length).toBeLessThan(2000);
    expect(line.endsWith(limit)).toBe(true);
  });
});
