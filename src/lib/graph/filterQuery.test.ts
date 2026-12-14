import { describe, expect, it } from "vitest";
import {
  buildLinesToken,
  buildPathToken,
  buildPickaxeToken,
  buildRegexToken,
  hasLinesFilter,
  splitQueryTokens,
  upsertFilterToken,
} from "./filterQuery";

describe("filterQuery", () => {
  it("quotes path tokens only when needed and escapes quotes", () => {
    expect(buildPathToken("src/auth.rs")).toBe("path:src/auth.rs");
    expect(buildPathToken("docs/my notes.md")).toBe('path:"docs/my notes.md"');
    expect(buildPathToken('a/"b".txt')).toBe('path:"a/\\"b\\".txt"');
  });

  it("builds pickaxe, regex, and lines tokens", () => {
    expect(buildPickaxeToken("oauth token")).toBe('pickaxe:"oauth token"');
    expect(buildRegexToken("fn\\s+verify")).toBe('regex:"fn\\\\s+verify"');
    expect(buildLinesToken(10, 40, "src/auth.rs")).toBe('lines:"10,40:src/auth.rs"');
    expect(buildLinesToken(0, 5, "a b.rs")).toBe('lines:"1,5:a b.rs"');
  });

  it("splits and upserts tokens without clobbering unrelated filters", () => {
    const initial = 'author:alice path:"docs/my notes.md" pickaxe:"old term"';
    expect(splitQueryTokens(initial)).toEqual([
      "author:alice",
      'path:"docs/my notes.md"',
      'pickaxe:"old term"',
    ]);
    expect(upsertFilterToken(initial, "pickaxe:", buildPickaxeToken("new term"))).toBe(
      'author:alice path:"docs/my notes.md" pickaxe:"new term"',
    );
    expect(upsertFilterToken("author:alice", "lines:", buildLinesToken(5, 12, "src/lib.rs"))).toBe(
      'author:alice lines:"5,12:src/lib.rs"',
    );
  });

  it("detects active lines: filters", () => {
    expect(hasLinesFilter('author:alice lines:"10,40:src/auth.rs"')).toBe(true);
    expect(hasLinesFilter("author:alice path:src/auth.rs")).toBe(false);
    expect(hasLinesFilter("lines:")).toBe(false);
  });
});
