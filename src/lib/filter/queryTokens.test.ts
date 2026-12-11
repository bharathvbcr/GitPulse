import { describe, expect, it } from "vitest";
import {
  formatFilterToken,
  formatFilterValue,
  formatLocalIsoDate,
  readFilterTokens,
  upsertFilterToken,
} from "./queryTokens";

describe("queryTokens", () => {
  it("quotes values containing spaces or quotes while leaving simple values bare", () => {
    expect(formatFilterValue("Alice")).toBe("Alice");
    expect(formatFilterValue("Jane Doe")).toBe('"Jane Doe"');
    expect(formatFilterToken("author", "Jane Doe")).toBe('author:"Jane Doe"');
    expect(formatFilterToken("path", "docs/Release Notes.md")).toBe('path:"docs/Release Notes.md"');
    expect(formatFilterToken("grep", 'say "hi"')).toBe('grep:"say \\"hi\\""');
  });

  it("reads git-native filter tokens from a mixed quoted query", () => {
    const parsed = readFilterTokens(
      'author:"Jane Doe" since:2026-11-01 until:2026-11-30 first-parent:true merges:no body:"issue #42" pickaxe:parse_token diff-regex:"fn\\s+parse" signed:good regex:true case:sensitive',
    );
    expect(parsed).toEqual({
      since: "2026-11-01",
      until: "2026-11-30",
      date: "",
      merges: "no",
      firstParent: true,
      grep: "",
      body: "issue #42",
      pickaxe: "parse_token",
      diffRegex: "fn\\s+parse",
      signed: "good",
      regex: true,
      caseSensitive: true,
    });
  });

  it("upserts, replaces, and removes tokens while preserving unrelated quoted tokens", () => {
    const base = 'author:"Jane Doe" path:"docs/Release Notes.md"';
    const withRegex = upsertFilterToken(base, "regex", "true");
    expect(withRegex).toBe('author:"Jane Doe" path:"docs/Release Notes.md" regex:true');

    const withMerges = upsertFilterToken(withRegex, "merges", "no");
    expect(withMerges).toBe('author:"Jane Doe" path:"docs/Release Notes.md" regex:true merges:no');

    const replacedMerges = upsertFilterToken(withMerges, "merges", "only");
    expect(replacedMerges).toBe('author:"Jane Doe" path:"docs/Release Notes.md" regex:true merges:only');

    const removedRegex = upsertFilterToken(replacedMerges, "regex", null);
    expect(removedRegex).toBe('author:"Jane Doe" path:"docs/Release Notes.md" merges:only');
  });

  it("formats local ISO dates as YYYY-MM-DD", () => {
    expect(formatLocalIsoDate(new Date(2026, 10, 5))).toBe("2026-11-05");
  });
});
