import { describe, expect, it } from "vitest";
import {
  readGraphFilterTokens,
  removeGraphFilterToken,
  setGraphFilterToken,
  toggleGraphFilterFlag,
} from "./graphFilterTokens";

describe("graphFilterTokens", () => {
  it("reads topology flags, date ranges, and quoted body grep while recognizing aliases", () => {
    const parsed = readGraphFilterTokens(
      'author:"Jane Doe" after:"2 weeks ago" before:2026-05-01 body:"fix race" --no-merges first-parent',
    );
    expect(parsed).toEqual({
      noMerges: true,
      firstParent: true,
      since: "2 weeks ago",
      until: "2026-05-01",
      grep: "fix race",
    });
  });

  it("toggles no-merges and first-parent without disturbing other tokens", () => {
    const base = 'date:2026-09-02 author:"Jane Doe"';
    const withNoMerges = toggleGraphFilterFlag(base, "no-merges");
    expect(withNoMerges).toBe('date:2026-09-02 author:"Jane Doe" no-merges');
    expect(toggleGraphFilterFlag(withNoMerges, "no-merges")).toBe(base);

    // Also removes --first-parent alias when toggling off.
    expect(toggleGraphFilterFlag("feat: --first-parent", "first-parent")).toBe("feat:");
  });

  it("sets, updates, quotes, and removes since:, until:, and grep: tokens", () => {
    let q = "author:alice";
    q = setGraphFilterToken(q, "since", "2 weeks ago");
    expect(q).toBe('author:alice since:"2 weeks ago"');

    q = setGraphFilterToken(q, "until", "2026-06-01");
    expect(q).toBe('author:alice since:"2 weeks ago" until:2026-06-01');

    q = setGraphFilterToken(q, "grep", "oauth callback");
    expect(q).toBe('author:alice since:"2 weeks ago" until:2026-06-01 grep:"oauth callback"');

    // Updating replaces the existing token (including aliases like body:).
    q = setGraphFilterToken("body:old author:alice", "grep", "new phrase");
    expect(q).toBe('author:alice grep:"new phrase"');

    // Empty value clears the token.
    q = setGraphFilterToken(q, "grep", "   ");
    expect(q).toBe("author:alice");

    // Explicit removal works for both flags and keyed tokens.
    expect(removeGraphFilterToken('since:"1 week ago" no-merges feat:', "since")).toBe(
      "no-merges feat:",
    );
    expect(removeGraphFilterToken("no-merges feat:", "no-merges")).toBe("feat:");
  });
});
