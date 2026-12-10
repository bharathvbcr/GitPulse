import { describe, expect, it } from "vitest";
import {
  buildMatchTicks,
  buildMatcher,
  escapeRegExp,
  hasUnboundedNesting,
  findMatches,
  firstMatchFrom,
  matchLabel,
  matchesInLine,
  replaceAllInText,
  replaceMatchInText,
  sliceTokensWithMatches,
  stepMatch,
  type LineMatchRange,
  type MatchTier,
} from "./lineSearch";
import { wallClockBudget } from "../testing/wallClock";

describe("buildMatcher", () => {
  it("treats a plain query literally, metacharacters and all", () => {
    const matcher = buildMatcher("a.c");
    expect(matcher?.test("abc")).toBe(false);
    expect(buildMatcher("a.c")?.test("a.c")).toBe(true);
  });

  it("honours the case-sensitive flag", () => {
    expect(buildMatcher("ABC")?.test("abc")).toBe(true);
    expect(buildMatcher("ABC", { caseSensitive: true })?.test("abc")).toBe(false);
  });

  it("honours the wholeWord flag for plain and regex queries", () => {
    expect(buildMatcher("foo", { wholeWord: true })?.test("foo bar")).toBe(true);
    expect(buildMatcher("foo", { wholeWord: true })?.test("foobar")).toBe(false);
    expect(buildMatcher("foo", { wholeWord: true })?.test("my_foo")).toBe(false);
    expect(buildMatcher("foo|bar", { regex: true, wholeWord: true })?.test("bar!")).toBe(true);
    expect(buildMatcher("foo|bar", { regex: true, wholeWord: true })?.test("barista")).toBe(false);
  });

  it("compiles a regex query when asked", () => {
    expect(buildMatcher("a.c", { regex: true })?.test("abc")).toBe(true);
  });

  it("returns null rather than throwing on a broken pattern", () => {
    expect(buildMatcher("([", { regex: true })).toBeNull();
  });

  it("refuses a pattern whose nesting can backtrack exponentially", () => {
    // `(a+)+c` against twenty-eight characters took 111 seconds before this
    // guard, and a JavaScript regex cannot be interrupted once it starts.
    expect(buildMatcher("(a+)+", { regex: true })).toBeNull();
    expect(hasUnboundedNesting("(a+)+")).toBe(true);
  });

  it("escapes a literal query, so nesting is impossible without regex mode", () => {
    expect(buildMatcher("(a+)+")).not.toBeNull();
  });

  /**
   * Ambiguous alternation under a quantifier contains no nested quantifier,
   * so the original rule passed it through. Measured on V8 before the guard
   * covered it: `(a|a)*$` took 6.3 s against 28 characters and quadruples
   * every two more; `(?:aa|a)*$` took 2.1 s at 38.
   */
  it("refuses a quantified group whose branches can start alike", () => {
    for (const pattern of [
      "(a|a)*",
      "(a|a)+",
      "(?:aa|a)*",
      "([a-z]|[a-z][a-z])*",
      "(a|b|ab)*",
      "(a|)*",
      "(\\d|\\w)+",
    ]) {
      expect(hasUnboundedNesting(pattern), pattern).toBe(true);
      expect(buildMatcher(pattern, { regex: true }), pattern).toBeNull();
    }
  });

  it("still allows alternation whose branches cannot start alike", () => {
    for (const pattern of ["(foo|bar)+", "(a|b)*", "(src|lib)/", "(\\d+)", "(?:x|y)+"]) {
      expect(hasUnboundedNesting(pattern), pattern).toBe(false);
      expect(buildMatcher(pattern, { regex: true }), pattern).not.toBeNull();
    }
  });

  /**
   * Bounded repetition is still repetition. The rule once recognized only
   * `*`, `+` and `{n,}`, so a group repeated `{n}` or `{n,m}` times bypassed
   * every check beneath it. Found by fuzzing, not by reading:
   * `(?:\w|(\w+){2,4}){3}$` was admitted twice over — neither `{3}` nor
   * `{2,4}` registered — and takes 5.0 s at 26 characters, tripling every two.
   */
  it("treats {n} and {n,m} repetition as repetition", () => {
    for (const pattern of [
      "(?:\\w|(\\w+){2,4}){3}",
      "(\\w+){2,4}",
      "(a+){2}",
      "(?:a|a){3}",
      "(a|a){2,5}",
    ]) {
      expect(hasUnboundedNesting(pattern), pattern).toBe(true);
    }
  });

  it("does not treat at-most-once repetition as repetition", () => {
    // One iteration has no partition to get wrong, so these stay usable.
    for (const pattern of ["(ab){1}", "(ab)?", "(ab){0,1}", "(a+){1}", "(a|a)?"]) {
      expect(hasUnboundedNesting(pattern), pattern).toBe(false);
    }
  });

  /**
   * The guard is a static approximation, so the property that matters is not
   * "every bad pattern is named" but "every pattern it ADMITS actually runs
   * fast". This drives the admitted ones against the input shape that makes
   * backtracking explode — a long run the pattern can split many ways,
   * ending in a character it cannot match.
   */
  it("every pattern it admits runs fast on an adversarial input", () => {
    const admitted = [
      "(foo|bar)+$",
      "(a|b)*$",
      "(\\d+)$",
      "a*$",
      "x?$",
      "(?:x|y)+$",
      "[a-z]+$",
      "^src/.*\\.ts$",
    ];
    const hostile = "a".repeat(40) + "!";
    for (const pattern of admitted) {
      expect(hasUnboundedNesting(pattern), pattern).toBe(false);
      const matcher = buildMatcher(pattern, { regex: true });
      expect(matcher, pattern).not.toBeNull();
      const started = performance.now();
      matcher?.test(hostile);
      // The class being caught is exponential backtracking, which on 40 `a`s
      // does not finish at all — so a second separates it from a linear match
      // exactly as decisively as 50 ms did, and survives a loaded machine.
      expect(performance.now() - started, pattern).toBeLessThan(wallClockBudget(1_000));
    }
  });

  it("treats an empty or blank query as no question asked", () => {
    expect(buildMatcher("")).toBeNull();
    expect(buildMatcher("   ")).toBeNull();
  });

  it("escapes every metacharacter it claims to", () => {
    const raw = ".*+?^${}()|[]\\";
    expect(new RegExp(`^${escapeRegExp(raw)}$`).test(raw)).toBe(true);
  });
});

describe("findMatches", () => {
  const lines = ["alpha beta", "beta gamma", "nothing here"];

  it("finds every occurrence, with its column and length", () => {
    expect(findMatches(lines, "beta").matches).toEqual([
      { lineIndex: 0, colStart: 6, length: 4 },
      { lineIndex: 1, colStart: 0, length: 4 },
    ]);
  });

  it("finds repeated hits within one line", () => {
    expect(findMatches(["aaa"], "a").matches).toHaveLength(3);
  });

  it("does not hang on a pattern that can match nothing", () => {
    // `exec` does not advance `lastIndex` past a zero-length match, so the
    // naive loop spins forever. Typing `*` into a search box must not hang.
    for (const pattern of ["a*", "\\b", "(?:)", "^", "$", "x?"]) {
      const started = Date.now();
      const result = findMatches(["hello world", "second line"], pattern, { regex: true });
      // Guards a non-advancing `exec` loop, which spins forever; any finite
      // bound catches that, so this one is sized for a busy box rather than
      // for how long two lines ought to take.
      expect(Date.now() - started, pattern).toBeLessThan(wallClockBudget(2_000));
      expect(result.invalid, pattern).toBe(false);
    }
  });

  it("keeps the non-empty hits of a pattern that can also match nothing", () => {
    expect(findMatches(["abc"], "b*", { regex: true }).matches).toEqual([
      { lineIndex: 0, colStart: 1, length: 1 },
    ]);
  });

  it("stops at the cap and says so instead of reporting a floor as a total", () => {
    const result = findMatches([Array.from({ length: 500 }, () => "x").join("")], "x", {
      maxMatches: 50,
    });
    expect(result.matches).toHaveLength(50);
    expect(result.truncated).toBe(true);
  });

  it("stops scanning further lines once the cap is reached", () => {
    // Counted, not timed. Walking all 10,000 lines instead of stopping at the
    // cap costs a few milliseconds, so no wall-clock bound could ever separate
    // the two — the old `< 200 ms` here passed whichever the code did. A lazy
    // source reports exactly how many lines were asked for.
    let touched = 0;
    const many = {
      length: 10_000,
      at: (_index: number) => {
        touched += 1;
        return "match";
      },
    };
    const result = findMatches(many, "match", { maxMatches: 10 });
    expect(result.matches).toHaveLength(10);
    expect(result.truncated).toBe(true);
    expect(touched, "the scan must stop at the cap, not walk every line").toBeLessThanOrEqual(11);
  });

  it("reports an unusable regex rather than an empty result", () => {
    const result = findMatches(lines, "([", { regex: true });
    expect(result.invalid).toBe(true);
    expect(result.reason).toBe("syntax");
    expect(result.matches).toEqual([]);
  });

  it("says WHY a pattern was refused, so the two cases read differently", () => {
    expect(findMatches(lines, "([a-z]+\\s*)+", { regex: true }).reason).toBe("unbounded");
    expect(findMatches(lines, "([", { regex: true }).reason).toBe("syntax");
  });

  it("stops at a wall-clock deadline and marks the result truncated", () => {
    const many = { length: 3_000_000, at: (i: number) => `line ${i} with words` };
    const started = Date.now();
    const result = findMatches(many, "words", { maxMatches: 10_000_000, maxMillis: 5 });
    expect(Date.now() - started).toBeLessThan(wallClockBudget(5_000));
    expect(result.truncated).toBe(true);
    expect(result.matches.length).toBeLessThan(3_000_000);
  });

  it("is not invalid merely because the query is empty", () => {
    expect(findMatches(lines, "", { regex: true }).invalid).toBe(false);
  });

  it("reads through an accessor so a caller can search a projection", () => {
    // The diff searches line content with the +/- marker stripped, without
    // materialising a second copy of a 300,000-line array.
    const raw = ["+added text", "-removed text", " context"];
    const result = findMatches(
      { length: raw.length, at: (i: number) => raw[i].slice(1) },
      "added",
    );
    expect(result.matches).toEqual([{ lineIndex: 0, colStart: 0, length: 5 }]);
  });

  it("scans a hundred thousand lines quickly, and completely when given the time", () => {
    const lots = Array.from({ length: 100_000 }, (_, i) => `line ${i} of text`);
    const started = Date.now();
    // The budget is passed rather than defaulted. Relying on the production
    // default (400 ms, a frame-budget decision for the UI) made this case a
    // claim about how fast the host is: under `npm run coverage` the scanner is
    // instrumented too, and the deadline legitimately cut a real run off at
    // 61,696 of 100,000 lines — the function behaving exactly as designed,
    // reported as a failure. The sibling deadline case below is the one that
    // asserts truncation, with `maxMillis` set for the same reason.
    const result = findMatches(lots, "of text", { maxMatches: 200_000, maxMillis: 60_000 });
    // Completeness is now independent of the clock, and `truncated` is asserted
    // with it: a short list that does not admit it is short is the failure this
    // case exists to catch.
    expect(result.matches).toHaveLength(100_000);
    expect(result.truncated).toBe(false);
    // Throughput is still guarded, at a bound a genuine regression would blow
    // through: the slowest rate ever observed here is the instrumented one
    // above, ~154k lines/s, which puts this scan near 0.65 s.
    expect(Date.now() - started).toBeLessThan(wallClockBudget(5_000));
  });

  it("returns no matches for an empty input", () => {
    expect(findMatches([], "a")).toEqual({ matches: [], truncated: false, invalid: false });
  });

  it("treats a zero cap as collecting nothing, not as unlimited", () => {
    expect(findMatches(["aaa"], "a", { maxMatches: 0 }).matches).toEqual([]);
  });
});

describe("matchesInLine", () => {
  it("resets the shared matcher so it does not skip the head of a later line", () => {
    const matcher = buildMatcher("a")!;
    const out: { lineIndex: number; colStart: number; length: number }[] = [];
    matchesInLine("aaa", matcher, 0, out, 10);
    matchesInLine("a", matcher, 1, out, 10);
    expect(out.filter((match) => match.lineIndex === 1)).toHaveLength(1);
  });

  it("appends nothing once the remaining budget is spent", () => {
    const out: { lineIndex: number; colStart: number; length: number }[] = [];
    expect(matchesInLine("aaa", buildMatcher("a")!, 0, out, 0)).toBe(0);
    expect(out).toEqual([]);
  });

  it("honours a partial budget", () => {
    const out: { lineIndex: number; colStart: number; length: number }[] = [];
    expect(matchesInLine("aaaa", buildMatcher("a")!, 0, out, 2)).toBe(2);
  });
});

describe("match navigation", () => {
  const matches = [
    { lineIndex: 2, colStart: 0, length: 1 },
    { lineIndex: 9, colStart: 0, length: 1 },
    { lineIndex: 40, colStart: 0, length: 1 },
  ];

  it("resumes from where the reader is looking", () => {
    expect(firstMatchFrom(matches, 0)).toBe(0);
    expect(firstMatchFrom(matches, 3)).toBe(1);
    expect(firstMatchFrom(matches, 41)).toBe(0);
  });

  it("answers -1 when there is nothing to resume to", () => {
    expect(firstMatchFrom([], 0)).toBe(-1);
  });

  it("wraps around in both directions", () => {
    expect(stepMatch(2, 3, 1)).toBe(0);
    expect(stepMatch(0, 3, -1)).toBe(2);
    expect(stepMatch(0, 3, 1)).toBe(1);
  });

  it("answers -1 for stepping through nothing", () => {
    expect(stepMatch(0, 0, 1)).toBe(-1);
  });
});

describe("matchLabel", () => {
  it("counts the current hit against the total", () => {
    expect(matchLabel({ matches: [{ lineIndex: 0, colStart: 0, length: 1 }], truncated: false, invalid: false }, 0))
      .toBe("1 of 1");
  });

  it("marks a capped count as a floor rather than a total", () => {
    const matches = Array.from({ length: 5 }, () => ({ lineIndex: 0, colStart: 0, length: 1 }));
    expect(matchLabel({ matches, truncated: true, invalid: false }, 1)).toBe("2 of 5+");
  });

  it("says a pattern is bad rather than reporting zero matches for it", () => {
    expect(matchLabel({ matches: [], truncated: false, invalid: true }, 0)).toBe("bad pattern");
  });

  it("distinguishes a refused pattern from a malformed one", () => {
    expect(
      matchLabel({ matches: [], truncated: false, invalid: true, reason: "unbounded" }, 0),
    ).toBe("pattern may not terminate");
  });

  it("says no matches when there are none, and labels a truncated zero-match scan partial", () => {
    expect(matchLabel({ matches: [], truncated: false, invalid: false }, 0)).toBe("no matches");
    expect(matchLabel({ matches: [], truncated: true, invalid: false }, 0)).toBe("no matches (partial)");
  });
});

describe("buildMatchTicks", () => {
  it("returns empty for empty matches, empty files, or non-positive bucket counts", () => {
    expect(buildMatchTicks([], 100, 0)).toEqual([]);
    expect(buildMatchTicks([{ lineIndex: 0, colStart: 0, length: 1 }], 0, 0)).toEqual([]);
    expect(buildMatchTicks([{ lineIndex: 0, colStart: 0, length: 1 }], 10, 0, 0)).toEqual([]);
  });

  it("buckets dense matches down to maxTicks and preserves active tick status", () => {
    const matches = Array.from({ length: 500 }, (_, i) => ({
      lineIndex: i,
      colStart: 0,
      length: 2,
    }));
    const ticks = buildMatchTicks(matches, 500, 250, 20);
    expect(ticks.length).toBeLessThanOrEqual(20);
    expect(ticks.filter((t) => t.active)).toHaveLength(1);
    expect(ticks.every((t) => t.topPercent >= 0 && t.topPercent <= 100)).toBe(true);
  });
});

describe("sliceTokensWithMatches", () => {
  interface TestToken {
    text: string;
    color: string;
    bold?: boolean;
  }

  const fallback = (text: string): TestToken => ({ text, color: "plain" });

  it("returns empty array for an empty line", () => {
    expect(sliceTokensWithMatches("", [], [{ start: 0, end: 1, active: true }], fallback)).toEqual([]);
  });

  it("tags all tokens with match: 'none' when there are no valid matches", () => {
    const tokens: TestToken[] = [
      { text: "const", color: "kw", bold: true },
      { text: " foo = 1", color: "plain" },
    ];
    const invalid: LineMatchRange[] = [
      { start: 3, end: 3, active: false },
      { start: Number.NaN, end: 5, active: true },
    ];
    const out = sliceTokensWithMatches("const foo = 1", tokens, invalid, fallback);
    expect(out).toEqual([
      { text: "const", color: "kw", bold: true, match: "none" satisfies MatchTier },
      { text: " foo = 1", color: "plain", match: "none" satisfies MatchTier },
    ]);
  });

  it("splits syntax tokens around passive and active matches without losing characters or colors", () => {
    const line = "let alphaBeta = 42;";
    const tokens: TestToken[] = [
      { text: "let ", color: "kw", bold: true },
      { text: "alphaBeta", color: "ident", bold: false },
      { text: " = 42;", color: "plain" },
    ];
    // Passive match covering "et al" across token 0 and token 1, plus active match "Beta" inside token 1.
    const matches: LineMatchRange[] = [
      { start: 1, end: 6, active: false },
      { start: 9, end: 13, active: true },
    ];
    const out = sliceTokensWithMatches(line, tokens, matches, fallback);
    expect(out.map((t) => t.text).join("")).toBe(line);
    expect(out).toEqual([
      { text: "l", color: "kw", bold: true, match: "none" },
      { text: "et ", color: "kw", bold: true, match: "match" },
      { text: "al", color: "ident", bold: false, match: "match" },
      { text: "pha", color: "ident", bold: false, match: "none" },
      { text: "Beta", color: "ident", bold: false, match: "active" },
      { text: " = 42;", color: "plain", match: "none" },
    ]);
  });

  it("prefers active tier when active and passive matches overlap and merges adjacent matching tokens", () => {
    const line = "abcdef";
    const tokens: TestToken[] = [
      { text: "ab", color: "ident" },
      { text: "cd", color: "ident" },
      { text: "ef", color: "num" },
    ];
    const matches: LineMatchRange[] = [
      { start: 0, end: 4, active: false },
      { start: 2, end: 4, active: true },
    ];
    const out = sliceTokensWithMatches(line, tokens, matches, fallback);
    expect(out).toEqual([
      { text: "ab", color: "ident", match: "match" },
      { text: "cd", color: "ident", match: "active" },
      { text: "ef", color: "num", match: "none" },
    ]);
  });

  it("falls back to single plain token when token lengths do not sum to line length", () => {
    const line = "hello world";
    const brokenTokens: TestToken[] = [{ text: "hello", color: "ident" }];
    const out = sliceTokensWithMatches(
      line,
      brokenTokens,
      [{ start: 6, end: 11, active: true }],
      fallback,
    );
    expect(out).toEqual([
      { text: "hello ", color: "plain", match: "none" },
      { text: "world", color: "plain", match: "active" },
    ]);
  });
});

describe("replaceMatchInText and replaceAllInText", () => {
  it("replaces a single match on the target line while preserving CRLF and LF line endings", () => {
    const text = "foo bar\r\nfoobar foo\r\n";
    const result = replaceMatchInText(
      text,
      { lineIndex: 1, colStart: 7, length: 3 },
      "baz",
    );
    expect(result).toBe("foo bar\r\nfoobar baz\r\n");
  });

  it("leaves text unchanged when a single match target is out of bounds", () => {
    expect(replaceMatchInText("abc", { lineIndex: 2, colStart: 0, length: 1 }, "x")).toBe("abc");
    expect(replaceMatchInText("abc", { lineIndex: 0, colStart: 2, length: 5 }, "x")).toBe("abc");
  });

  it("replaces all matches respecting wholeWord and caseSensitive while preserving line endings", () => {
    const text = "foo foobar Foo\r\nbar foo\r\n";
    const whole = replaceAllInText(text, "foo", "baz", {
      caseSensitive: true,
      wholeWord: true,
    });
    expect(whole).toEqual({
      text: "baz foobar Foo\r\nbar baz\r\n",
      count: 2,
      invalid: false,
    });

    const insensitive = replaceAllInText(text, "foo", "baz", {
      caseSensitive: false,
      wholeWord: true,
    });
    expect(insensitive).toEqual({
      text: "baz foobar baz\r\nbar baz\r\n",
      count: 3,
      invalid: false,
    });
  });

  it("treats replacement strings literally in replaceAllInText without $-interpolation", () => {
    const res = replaceAllInText("foo foo", "foo", "$&$1", { wholeWord: true });
    expect(res).toEqual({ text: "$&$1 $&$1", count: 2, invalid: false });
  });
});
