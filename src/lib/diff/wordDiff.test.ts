import { describe, expect, it } from "vitest";
import {
  annotateRange,
  annotateUnifiedDiff,
  computeWordDiff,
  createParseCache,
  emptyDiffCopy,
  isImagePath,
  parseUnifiedDiff,
  replacementBlockBounds,
} from "./wordDiff";

describe("computeWordDiff", () => {
  it("highlights a single replaced number", () => {
    const diff = computeWordDiff("let count = 42;", "let count = 100;");
    expect(diff.original_segments).toEqual([
      { kind: "Equal", text: "let count = " },
      { kind: "Removed", text: "42" },
      { kind: "Equal", text: ";" },
    ]);
    expect(diff.modified_segments).toEqual([
      { kind: "Equal", text: "let count = " },
      { kind: "Added", text: "100" },
      { kind: "Equal", text: ";" },
    ]);
  });

  it("short-circuits huge minified lines", () => {
    const diff = computeWordDiff("a".repeat(60_000), "b".repeat(60_000));
    expect(diff.original_segments).toHaveLength(1);
    expect(diff.original_segments[0].kind).toBe("Removed");
    expect(diff.modified_segments[0].kind).toBe("Added");
  });

  it("handles prefix and suffix trimming without overlap on repeated tokens", () => {
    // Pure insertion in the middle (midOldLen === 0)
    const inserted = computeWordDiff("foo bar", "foo baz bar");
    expect(inserted.original_segments).toEqual([{ kind: "Equal", text: "foo bar" }]);
    expect(inserted.modified_segments).toEqual([
      { kind: "Equal", text: "foo " },
      { kind: "Added", text: "baz " },
      { kind: "Equal", text: "bar" },
    ]);

    // Pure deletion in the middle (midNewLen === 0)
    const deleted = computeWordDiff("foo baz bar", "foo bar");
    expect(deleted.original_segments).toEqual([
      { kind: "Equal", text: "foo " },
      { kind: "Removed", text: "baz " },
      { kind: "Equal", text: "bar" },
    ]);
    expect(deleted.modified_segments).toEqual([{ kind: "Equal", text: "foo bar" }]);

    // Repeated tokens where prefix + suffix must stay bounded by min(oldLen, newLen)
    const repeated = computeWordDiff("a a a", "a a");
    expect(repeated.original_segments.map((s) => s.text).join("")).toBe("a a a");
    expect(repeated.modified_segments.map((s) => s.text).join("")).toBe("a a");
    expect(repeated.modified_segments).toEqual([{ kind: "Equal", text: "a a" }]);
    expect(repeated.original_segments.filter((s) => s.kind === "Removed")).toHaveLength(1);
  });

  it("merges Equal segments cleanly across trimmed prefix/suffix and middle LCS boundaries", () => {
    // Middle LCS starts with Equal("x") on the original side right after trimmed prefix "a ",
    // and ends with Equal("y") right before trimmed suffix " end".
    const diff = computeWordDiff("a x p y end", "a z x q y w end");
    expect(diff.original_segments.map((s) => s.text).join("")).toBe("a x p y end");
    expect(diff.modified_segments.map((s) => s.text).join("")).toBe("a z x q y w end");
    for (const segments of [diff.original_segments, diff.modified_segments]) {
      for (let i = 1; i < segments.length; i++) {
        expect(segments[i].kind).not.toBe(segments[i - 1].kind);
      }
    }
  });

  it("handles high-edit-distance 500-token lines without Uint16 overflow or loss", () => {
    const oldWords = Array.from({ length: 260 }, (_, i) => `old_${i}`);
    const newWords = Array.from({ length: 260 }, (_, i) => (i % 5 === 0 ? `old_${i}` : `new_${i}`));
    const oldLine = oldWords.join(" ");
    const newLine = newWords.join(" ");
    const diff = computeWordDiff(oldLine, newLine);
    expect(diff.original_segments.map((s) => s.text).join("")).toBe(oldLine);
    expect(diff.modified_segments.map((s) => s.text).join("")).toBe(newLine);
    expect(diff.original_segments.some((s) => s.kind === "Equal")).toBe(true);
    expect(diff.original_segments.some((s) => s.kind === "Removed")).toBe(true);
    expect(diff.modified_segments.some((s) => s.kind === "Added")).toBe(true);
  });

  it("matches reference 2D string LCS segments on diverse inputs", () => {
    const referenceWordDiff = (oldLine: string, newLine: string) => {
      const tokenize = (line: string): string[] => {
        const tokens: string[] = [];
        let i = 0;
        while (i < line.length) {
          if (tokens.length >= 500) {
            tokens.push(line.slice(i));
            break;
          }
          const start = i;
          const isAlnum = /[A-Za-z0-9_]/.test(line[i]);
          i += 1;
          while (i < line.length && /[A-Za-z0-9_]/.test(line[i]) === isAlnum) i += 1;
          tokens.push(line.slice(start, i));
        }
        return tokens;
      };
      const oldTokens = tokenize(oldLine);
      const newTokens = tokenize(newLine);
      const m = oldTokens.length;
      const n = newTokens.length;
      const dp: number[][] = Array.from({ length: m + 1 }, () => Array(n + 1).fill(0));
      for (let i = 1; i <= m; i++) {
        for (let j = 1; j <= n; j++) {
          dp[i][j] =
            oldTokens[i - 1] === newTokens[j - 1]
              ? dp[i - 1][j - 1] + 1
              : Math.max(dp[i - 1][j], dp[i][j - 1]);
        }
      }
      let i = m;
      let j = n;
      const origRev: Array<{ kind: "Equal" | "Added" | "Removed"; text: string }> = [];
      const modRev: Array<{ kind: "Equal" | "Added" | "Removed"; text: string }> = [];
      while (i > 0 || j > 0) {
        if (i > 0 && j > 0 && oldTokens[i - 1] === newTokens[j - 1]) {
          origRev.push({ kind: "Equal", text: oldTokens[i - 1] });
          modRev.push({ kind: "Equal", text: newTokens[j - 1] });
          i -= 1;
          j -= 1;
        } else if (j > 0 && (i === 0 || dp[i][j - 1] >= dp[i - 1][j])) {
          modRev.push({ kind: "Added", text: newTokens[j - 1] });
          j -= 1;
        } else {
          origRev.push({ kind: "Removed", text: oldTokens[i - 1] });
          i -= 1;
        }
      }
      const merge = (segs: Array<{ kind: "Equal" | "Added" | "Removed"; text: string }>) => {
        const out: Array<{ kind: "Equal" | "Added" | "Removed"; text: string }> = [];
        for (const s of segs.reverse()) {
          const last = out[out.length - 1];
          if (last && last.kind === s.kind) last.text += s.text;
          else out.push({ ...s });
        }
        return out;
      };
      return { original_segments: merge(origRev), modified_segments: merge(modRev) };
    };

    const cases: Array<[string, string]> = [
      ["const value_1 = compute(foo, bar_2);", "const value_1 = compute(baz, bar_2, 42);"],
      ["alpha beta gamma delta epsilon", "alpha BETA gamma DELTA zeta"],
      ["fn parse(a: &str) -> Result<u32, Err>", "fn parse(a: &str, b: usize) -> Result<u64, Err>"],
      ["fix 🎉 parser_v1 [ok]", "fix 🎊 parser_v2 [ok]!"],
      ["0123456789_AZaz!@#", "0123456789_AZaz$%^"],
    ];

    for (const [oldLine, newLine] of cases) {
      expect(computeWordDiff(oldLine, newLine)).toEqual(referenceWordDiff(oldLine, newLine));
    }
  });
});

describe("annotateUnifiedDiff", () => {
  it("pairs adjacent delete/add lines with word segments", () => {
    const lines = annotateUnifiedDiff("@@ -1 +1 @@\n-foo bar\n+foo baz\n");
    expect(lines[1].type).toBe("del");
    expect(lines[1].segments?.some((s) => s.kind === "Removed" && s.text === "bar")).toBe(true);
    expect(lines[2].segments?.some((s) => s.kind === "Added" && s.text === "baz")).toBe(true);
  });
});

describe("isImagePath", () => {
  it("detects common image extensions", () => {
    expect(isImagePath("logo.png")).toBe(true);
    expect(isImagePath("src/main.rs")).toBe(false);
  });
});

describe("parseUnifiedDiff", () => {
  const sample = [
    "diff --git a/src/a.rs b/src/a.rs",
    "--- a/src/a.rs",
    "+++ b/src/a.rs",
    "@@ -3,4 +3,5 @@ fn main() {",
    " ctx keeps both",
    "-old line one",
    "+new line one",
    " more context",
    "\\ No newline at end of file",
  ].join("\n");

  it("tracks real line numbers from hunk headers", () => {
    const lines = parseUnifiedDiff(sample);
    const ctx = lines.find((l) => l.content === " ctx keeps both");
    expect(ctx?.oldNo).toBe(3);
    expect(ctx?.newNo).toBe(3);
    const del = lines.find((l) => l.type === "del");
    expect(del?.oldNo).toBe(4);
    expect(del?.newNo).toBeUndefined();
    const add = lines.find((l) => l.type === "add");
    expect(add?.newNo).toBe(4);
    const after = lines.find((l) => l.content === " more context");
    // del consumed old line 4; add consumed new line 4, so the next shared
    // row is 5 in both files.
    expect(after?.oldNo).toBe(5);
    expect(after?.newNo).toBe(5);
  });

  it("classifies no-newline markers as headers, not content", () => {
    const lines = parseUnifiedDiff(sample);
    const marker = lines.find((l) => l.content.startsWith("\\"));
    expect(marker?.type).toBe("hdr");
  });

  it("tolerates missing hunk headers by omitting numbers instead of lying", () => {
    const lines = parseUnifiedDiff("-x\n+y\n");
    expect(lines[0].oldNo).toBeUndefined();
    expect(lines[1].newNo).toBeUndefined();
  });

  it("returns zero rows for empty and nullish input (no phantom row)", () => {
    // CHANGED: the old split("\n") behavior fabricated one {type:"meta",
    // content:""} row for "" — a phantom that made the UI's EmptyState
    // unreachable and inflated row counts. An empty diff is zero rows.
    expect(parseUnifiedDiff("")).toEqual([]);
    expect(parseUnifiedDiff(null as unknown as string)).toEqual([]);
    expect(parseUnifiedDiff(undefined as unknown as string)).toEqual([]);
  });

  it("drops only the newline-terminator artifact, not genuine blank lines", () => {
    const trailingCtx = parseUnifiedDiff("@@ -1,2 +1,2 @@\n a\n\n");
    expect(trailingCtx.map((l) => l.type)).toEqual(["hdr", "ctx", "ctx"]);
    expect(trailingCtx[2].content).toBe("");
    // A mid-diff blank context line stays exactly one row.
    const midBlank = parseUnifiedDiff("@@ -1,3 +1,3 @@\n a\n\n c\n");
    expect(midBlank).toHaveLength(4);
  });

  it("flags noNewline on the add/del row each marker annotates", () => {
    const both = parseUnifiedDiff(
      [
        "@@ -1,2 +1,2 @@",
        " shared",
        "-old tail",
        "\\ No newline at end of file",
        "+new tail",
        "\\ No newline at end of file",
      ].join("\n")
    );
    const del = both.find((l) => l.type === "del");
    const add = both.find((l) => l.type === "add");
    expect(del?.noNewline).toBe(true);
    expect(add?.noNewline).toBe(true);
    // The markers themselves stay displayable hdr rows.
    expect(both.filter((l) => l.content.startsWith("\\")).map((l) => l.type)).toEqual([
      "hdr",
      "hdr",
    ]);
    // Context rows are never flagged.
    expect(both[1].noNewline).toBeUndefined();
  });

  it("does not flag a row when the marker does not immediately follow one", () => {
    const rows = parseUnifiedDiff("@@ -1,2 +1,2 @@\n-old\n ctx\n\\ No newline at end of file\n");
    expect(rows[1].noNewline).toBeUndefined();
    // Marker before any body row: nothing to flag.
    const leading = parseUnifiedDiff("@@ -1 +1 @@\n\\ No newline at end of file\n+a\n");
    expect(leading[0].type).toBe("hdr");
    expect(leading[1].noNewline).toBeUndefined();
  });

  describe("noNewline flag follows whatever row the marker follows", () => {
    const MARK = "\\ No newline at end of file";
    const flags = (raw: string) =>
      parseUnifiedDiff(raw)
        .filter((l) => l.type === "add" || l.type === "del" || l.type === "ctx")
        .map((l) => `${l.type}:${l.noNewline ? "nn" : "-"}`);

    it("flags a context row the marker follows at the end of a hunk", () => {
      expect(flags(["@@ -1,2 +1,2 @@", "-a", "+b", " tail", MARK].join("\n"))).toEqual([
        "del:-",
        "add:-",
        "ctx:nn",
      ]);
    });

    it("flags a context row mid-file and leaves the others alone", () => {
      expect(flags(["@@ -1,3 +1,3 @@", " one", " two", MARK, " three"].join("\n"))).toEqual([
        "ctx:-",
        "ctx:nn",
        "ctx:-",
      ]);
    });

    it("still flags add and del rows, old side only and new side only", () => {
      expect(flags(["@@ -1,2 +1,2 @@", " keep", "-old", MARK, "+new"].join("\n"))).toEqual([
        "ctx:-",
        "del:nn",
        "add:-",
      ]);
      expect(flags(["@@ -1,2 +1,2 @@", " keep", "-old", "+new", MARK].join("\n"))).toEqual([
        "ctx:-",
        "del:-",
        "add:nn",
      ]);
    });

    it("flags nothing for a marker first in a hunk or right after a hunk header", () => {
      expect(flags(["@@ -1 +1 @@", MARK, " a"].join("\n"))).toEqual(["ctx:-"]);
      expect(flags(["@@ -1 +1 @@", " a", "@@ -5 +5 @@", MARK, "+b"].join("\n"))).toEqual([
        "ctx:-",
        "add:-",
      ]);
    });

    it("a second marker in a row does not flag anything twice", () => {
      const rows = parseUnifiedDiff(["@@ -1 +1 @@", " a", MARK, MARK].join("\n"));
      expect(rows.map((r) => `${r.type}:${r.noNewline ? "nn" : "-"}`)).toEqual([
        "hdr:-",
        "ctx:nn",
        "hdr:-",
        "hdr:-",
      ]);
    });

    it("keeps a CRLF row's carriage return as content while flagging it", () => {
      const rows = parseUnifiedDiff(["@@ -1 +1 @@", " tail\r", MARK].join("\n"));
      expect(rows[1]).toMatchObject({ type: "ctx", content: " tail\r", noNewline: true });
    });

    it("flags only the last hunk when the marker is in it", () => {
      expect(
        flags(
          ["@@ -1,2 +1,2 @@", " a", "-b", "+c", "@@ -9,2 +9,2 @@", "-x", "+y", " z", MARK].join("\n")
        )
      ).toEqual(["ctx:-", "del:-", "add:-", "del:-", "add:-", "ctx:nn"]);
    });

    it("does not flag a marker outside a hunk body", () => {
      const rows = parseUnifiedDiff(["diff --git a/f b/f", "--- a/f", "+++ b/f", MARK].join("\n"));
      expect(rows.some((r) => r.noNewline)).toBe(false);
    });
  });

  it("parses padded hunk headers via relaxed whitespace matching", () => {
    const rows = parseUnifiedDiff("@@  -5 +5  @@ padded\n+five\n");
    expect(rows[0].type).toBe("hdr");
    expect(rows[1]).toMatchObject({ type: "add", newNo: 5 });
  });

  it("resets numbering when an @@ line resists parsing, never inheriting stale counters", () => {
    // CHANGED: previously the counters from the previous hunk leaked across
    // the malformed header ("stale +5 kept counting"), so body rows carried
    // cross-file line numbers. Undefined beats a lie.
    const rows = parseUnifiedDiff("@@ -5,1 +5,1 @@\n-a\n@@ garbage\n+b\n");
    expect(rows.map((r) => r.type)).toEqual(["hdr", "del", "hdr", "add"]);
    expect(rows[1].oldNo).toBe(5);
    expect(rows[3].oldNo).toBeUndefined();
    expect(rows[3].newNo).toBeUndefined();
  });

  it("classifies every GIT binary patch payload line as binary until the next file", () => {
    // Realistic shape: git emits `literal <size>` then base85 chunks. Those
    // chunks can begin with '+' or '-'; routing them through the normal
    // classifier manufactured phantom add/del rows out of opaque payload.
    const binaryPatch = [
      "diff --git a/logo.png b/logo.png",
      "index 8422ab5..bd1e6d4 100644",
      "GIT binary patch",
      "literal 1642",
      "YcmZo$u}yD&7z`?;V0m#F1RM)FhN8C0+00001",
      "-cmZo%Kx~9QfR!2tLwPqE+b7GdA4jH6sT00000",
      "",
      "literal 987",
      "ZcmZo&Np^1WdXe@#YvU2rS3tM4nB5cD6f00000",
      "",
      ].join("\n");
    const rows = parseUnifiedDiff(binaryPatch);
    expect(rows[0].type).toBe("meta");
    expect(rows.find((l) => l.content === "GIT binary patch")?.type).toBe("binary");
    const payloadTypes = rows.slice(3).map((l) => ({ t: l.type, c: l.content }));
    expect(payloadTypes).toEqual([
      { t: "binary", c: "literal 1642" },
      { t: "binary", c: "YcmZo$u}yD&7z`?;V0m#F1RM)FhN8C0+00001" },
      { t: "binary", c: "-cmZo%Kx~9QfR!2tLwPqE+b7GdA4jH6sT00000" },
      // Genuine blank separator line between git's literal chunks.
      { t: "binary", c: "" },
      { t: "binary", c: "literal 987" },
      { t: "binary", c: "ZcmZo&Np^1WdXe@#YvU2rS3tM4nB5cD6f00000" },
    ]);
    expect(rows.filter((l) => l.type === "add" || l.type === "del")).toHaveLength(0);
  });

  it("exits the binary section at the next diff --git header", () => {
    const twoFiles =
      "diff --git a/a.bin b/a.bin\nGIT binary patch\nliteral 10\n+payload\n" +
      "diff --git a/b.txt b/b.txt\n--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-x\n+y";
    const rows = parseUnifiedDiff(twoFiles);
    const secondFileStart = rows.findIndex(
      (l) => l.content === "diff --git a/b.txt b/b.txt"
    );
    expect(rows[secondFileStart].type).toBe("meta");
    expect(rows[secondFileStart + 4]).toMatchObject({ type: "del", oldNo: 1 });
    expect(rows[secondFileStart + 5]).toMatchObject({ type: "add", newNo: 1 });
  });
});

describe("createParseCache", () => {
  it("returns the identical array for the identical string reference", () => {
    const cache = createParseCache();
    const raw = "@@ -1 +1 @@\n-a\n+b\n";
    const first = cache.parse(raw);
    const second = cache.parse(raw);
    expect(second).toBe(first);
  });

  it("reparses when the input content differs", () => {
    const cache = createParseCache();
    const first = cache.parse("@@ -1 +1 @@\n-a\n+b\n");
    const second = cache.parse("@@ -1 +1 @@\n-c\n+d\n");
    expect(second).not.toBe(first);
    expect(second.map((l) => l.content)).toEqual(["@@ -1 +1 @@", "-c", "+d"]);
  });

  it("misses (and reparses) for non-primitive string inputs", () => {
    // JS string primitives compare by value, so "reference identity" for
    // strings means: a store holding one stable string keeps hitting the
    // cache. Only a boxed String object breaks `===` and forces a reparse —
    // pinned to show the guard is `===`, not deep equality.
    const cache = createParseCache();
    const raw = "@@ -1 +1 @@\n-a\n+b\n";
    const first = cache.parse(raw);
    const boxed = new String(raw) as unknown as string;
    const second = cache.parse(boxed);
    expect(second).not.toBe(first);
    expect(second).toEqual(first);
  });

  it("preserves mutated line objects (segments) across cache hits", () => {
    const cache = createParseCache();
    const raw = "@@ -1 +1 @@\n-foo bar\n+foo baz\n";
    const first = cache.parse(raw);
    annotateRange(first, 0, first.length);
    const segmentsBefore = first.map((l) => l.segments);
    // A background store publication re-parses the same string; the cached
    // array with its attached word-diff segments comes back untouched.
    const again = cache.parse(raw);
    expect(again).toBe(first);
    expect(again.map((l) => l.segments)).toEqual(segmentsBefore);
  });

  it("treats null as the empty diff and caches it like any other input", () => {
    const cache = createParseCache();
    expect(cache.parse(null)).toEqual([]);
    expect(cache.parse(null)).toBe(cache.parse(null));
    const raw = "@@ -1 +1 @@\n+x\n";
    expect(cache.parse(raw)).toHaveLength(2);
    expect(cache.parse(null)).toEqual([]);
  });
});

describe("replacementBlockBounds", () => {
  const blockRaw = [
    "@@ -1,6 +1,6 @@",
    " lead",
    "-alpha one",
    "-beta two",
    "-gamma three",
    "+ALPHA one",
    "+BETA two",
    "+GAMMA three",
    " tail",
  ].join("\n");

  function parsedBlock() {
    return parseUnifiedDiff(blockRaw);
  }

  function boundsOfIndex(index: number): [number, number] {
    const lines = parsedBlock();
    return replacementBlockBounds(lines, index)!;
  }

  it("spans the whole del-run plus add-run regardless of entry row", () => {
    // Rows: 0 hdr, 1 ctx, 2-4 dels, 5-7 adds, 8 ctx.
    for (const index of [2, 3, 4, 5, 6, 7]) {
      expect(boundsOfIndex(index)).toEqual([2, 8]);
    }
  });

  it("annotating from ANY straddling sub-window pairs the full block correctly", () => {
    // Regression for the straddling-window mispair: a caller whose visible
    // window covers only part of the block must still annotate with the
    // FULL block bounds, else del[2] would pair against add[5] and shift
    // every subsequent pair by one. Simulate windows anchored at each row.
    const full = parsedBlock();
    annotateRange(full, 0, full.length);
    for (const anchor of [2, 3, 4, 5, 6, 7]) {
      const sliced = parsedBlock();
      const [start, end] = replacementBlockBounds(sliced, anchor)!;
      annotateRange(sliced, start, end);
      expect(sliced.map((l) => l.segments)).toEqual(full.map((l) => l.segments));
    }
  });

  it("returns null for non-content rows and out-of-range indices", () => {
    const lines = parsedBlock();
    expect(replacementBlockBounds(lines, 0)).toBeNull(); // hdr
    expect(replacementBlockBounds(lines, 1)).toBeNull(); // ctx
    expect(replacementBlockBounds(lines, 99)).toBeNull();
    expect(replacementBlockBounds([], 0)).toBeNull();
  });
});

describe("annotateRange", () => {
  function pairDiff(count: number): string {
    const parts: string[] = ["@@ -1 +1 @@"];
    for (let i = 0; i < count; i++) {
      parts.push(`-old ${i}`, `+new ${i}`);
    }
    return parts.join("\n");
  }

  it("annotates only pairs inside the requested window", () => {
    const parsed = parseUnifiedDiff(pairDiff(50));
    // Window over rows 10..14: those pairs get segments, nothing else does.
    annotateRange(parsed, 11, 13);
    const annotated = parsed.filter((l) => l.segments !== undefined).length;
    expect(annotated).toBeGreaterThan(0);
    expect(annotated).toBeLessThanOrEqual(2);
  });

  it("skips pairs already annotated (memoized segments stay put)", () => {
    const parsed = parseUnifiedDiff("@@ -1 +1 @@\n-foo bar\n+foo baz\n");
    annotateRange(parsed, 0, parsed.length);
    const withSegments = parsed.map((l) => l.segments);
    // A second pass must not clear or recompute them.
    annotateRange(parsed, 0, parsed.length);
    expect(parsed.map((l) => l.segments)).toEqual(withSegments);
  });

  it("pairs a multi-line replacement block, not only the first adjacent pair", () => {
    const parsed = parseUnifiedDiff(
      ["@@ -1,3 +1,3 @@", "-alpha one", "-beta two", "-gamma three", "+ALPHA one", "+BETA two", "+GAMMA three"].join(
        "\n"
      )
    );
    annotateRange(parsed, 0, parsed.length);
    const dels = parsed.filter((l) => l.type === "del");
    const adds = parsed.filter((l) => l.type === "add");
    expect(dels).toHaveLength(3);
    expect(adds).toHaveLength(3);
    expect(dels.every((l) => l.segments && l.segments.length > 0)).toBe(true);
    expect(adds.every((l) => l.segments && l.segments.length > 0)).toBe(true);
    expect(dels[1].segments?.some((s) => s.kind === "Removed" && s.text.includes("beta"))).toBe(true);
    expect(adds[1].segments?.some((s) => s.kind === "Added" && s.text.includes("BETA"))).toBe(true);
  });

  it("returns an empty slice for out-of-bounds ranges", () => {
    const parsed = parseUnifiedDiff("+x\n");
    expect(annotateRange(parsed, 99, 120)).toHaveLength(0);
  });
});

describe("parseUnifiedDiff meta classification", () => {
  const gitShowPayload = [
    "commit 9f8e7d6c5b4a (HEAD -> main, origin/main)",
    "Author: Ada Lovelace <ada@example.com>",
    "Date:   Mon Aug 24 10:00:00 2026 +0000",
    "",
    "    feat: add parser and drop legacy asset",
    "",
    "diff --git a/src/parser.rs b/src/parser.rs",
    "index e69de29..4b825dc 100644",
    "--- a/src/parser.rs",
    "+++ b/src/parser.rs",
    "@@ -1,2 +1,3 @@",
    " fn main() {",
    "+    parser::run();",
    " }",
    "diff --git a/src/legacy.rs b/src/legacy.rs",
    "deleted file mode 100644",
    "index 4b825dc..e69de29",
    "--- a/src/legacy.rs",
    "+++ /dev/null",
    "@@ -1 +0,0 @@",
    "-legacy",
    "diff --git a/logo.png b/logo.png",
    "similarity index 92%",
    "rename from assets/logo_old.png",
    "rename to logo.png",
    "diff --git a/diagram.png b/diagram.png",
    "index 1111111..2222222 100644",
    "Binary files a/diagram.png and b/diagram.png differ",
  ].join("\n");

  it("classifies commit metadata as meta instead of fake context rows", () => {
    const lines = parseUnifiedDiff(gitShowPayload);
    const indexRow = lines.find((l) => l.content.startsWith("index "));
    expect(indexRow?.type).toBe("meta");
    const deletedRow = lines.find((l) => l.content.startsWith("deleted file mode "));
    expect(deletedRow?.type).toBe("meta");
    const similarityRow = lines.find((l) => l.content.startsWith("similarity index "));
    expect(similarityRow?.type).toBe("meta");
    const renameFromRow = lines.find((l) => l.content.startsWith("rename from "));
    expect(renameFromRow?.type).toBe("meta");
    // Nothing that is metadata leaks into the context stream.
    const ctxContents = lines.filter((l) => l.type === "ctx").map((l) => l.content);
    expect(ctxContents).toEqual([" fn main() {", " }"]);
  });

  it("never counts meta or binary rows toward content stats", () => {
    const lines = parseUnifiedDiff(gitShowPayload);
    const contentRows = lines.filter((l) => l.type === "add" || l.type === "del" || l.type === "ctx");
    expect(contentRows.map((l) => l.content)).toEqual([
      " fn main() {",
      "+    parser::run();",
      " }",
      "-legacy",
    ]);
  });

  it("surfaces a distinct binary notice row for Binary files lines", () => {
    const lines = parseUnifiedDiff(gitShowPayload);
    const binary = lines.filter((l) => l.type === "binary").map((l) => l.content);
    expect(binary).toEqual(["Binary files a/diagram.png and b/diagram.png differ"]);
    expect(binary[0]).not.toContain("GIT binary patch");
  });

  it("classifies GIT binary patch payload sections as binary rows", () => {
    // CHANGED: everything after `GIT binary patch` belongs to the opaque
    // base85 payload; "literal 10" used to fall out as a bare meta row.
    const lines = parseUnifiedDiff("diff --git a/a.bin b/a.bin\nGIT binary patch\nliteral 10\n");
    expect(lines[1].type).toBe("binary");
    expect(lines[2].type).toBe("binary");
  });

  it("keeps hunk line numbers intact across a meta boundary", () => {
    const twoFile = [
      "diff --git a/a.txt b/a.txt",
      "--- a/a.txt",
      "+++ b/a.txt",
      "@@ -1 +1 @@",
      "-one",
      "+uno",
      "diff --git a/b.txt b/b.txt",
      "--- a/b.txt",
      "+++ b/b.txt",
      "@@ -5 +5 @@",
      "+five",
    ].join("\n");
    const lines = parseUnifiedDiff(twoFile);
    const five = lines.find((l) => l.type === "add" && l.content === "+five");
    expect(five?.newNo).toBe(5);
  });
});

describe("emptyDiffCopy", () => {
  it("explains clean merges instead of claiming nothing is selected", () => {
    const copy = emptyDiffCopy(true);
    expect(copy.title).toMatch(/merge/i);
    expect(copy.hint).toMatch(/cleanly|parent/i);
  });

  it("keeps the plain selection prompt for non-merges", () => {
    expect(emptyDiffCopy(false).title).toBe("No diff selected");
  });
});

describe("annotateUnifiedDiff whole-diff path", () => {
  it("still pairs adjacent delete/add lines end to end", () => {
    const lines = annotateUnifiedDiff("@@ -1 +1 @@\n-foo bar\n+foo baz\nctx\n");
    expect(lines[1].segments?.some((s) => s.kind === "Removed")).toBe(true);
    expect(lines[2].segments?.some((s) => s.kind === "Added")).toBe(true);
    expect(lines[3].segments).toBeUndefined();
  });
});
