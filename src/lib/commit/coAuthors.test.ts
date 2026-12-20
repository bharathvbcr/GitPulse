// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  MAX_CO_AUTHOR_FIELD_LEN,
  appendCoAuthorTrailer,
  extractRecentCoAuthors,
  formatCoAuthorTrailer,
  hasCoAuthorTrailer,
  isCoAuthorTrailerOnly,
  parseCoAuthorInput,
} from "./coAuthors";

describe("coAuthors", () => {
  it("deduplicates recent authors by lowercased email and skips invalid rows", () => {
    const authors = extractRecentCoAuthors([
      { author_name: "Ada Lovelace", author_email: "ada@example.com" },
      { author_name: "Ada L.", author_email: "ADA@EXAMPLE.COM" },
      { author_name: "Bad\nActor", author_email: "bad@example.com" },
      { author_name: "No Email", author_email: "not-an-email" },
      { author_name: "Grace Hopper", author_email: "grace@navy.mil" },
    ]);
    expect(authors).toEqual([
      { name: "Ada Lovelace", email: "ada@example.com" },
      { name: "Grace Hopper", email: "grace@navy.mil" },
    ]);
  });

  it("formats and parses valid Name <email> co-authors", () => {
    expect(parseCoAuthorInput("  Linus Torvalds <torvalds@linux-foundation.org>  ")).toEqual({
      ok: true,
      author: { name: "Linus Torvalds", email: "torvalds@linux-foundation.org" },
      trailer: "Co-authored-by: Linus Torvalds <torvalds@linux-foundation.org>",
    });
  });

  it("rejects control characters, CR/LF/NUL injection, angle brackets, whitespace, and oversized fields", () => {
    expect(formatCoAuthorTrailer("Alice\nSigned-off-by: Evil", "alice@example.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice\rBob", "alice@example.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice\u0000", "alice@example.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice <admin>", "alice@example.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice", "alice @example.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice", "alice@exam>ple.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice", "alice").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice", "@example.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice", "alice@").ok).toBe(false);
    expect(formatCoAuthorTrailer("a".repeat(MAX_CO_AUTHOR_FIELD_LEN + 1), "a@b.com").ok).toBe(false);
    expect(formatCoAuthorTrailer("Alice", `${"a".repeat(MAX_CO_AUTHOR_FIELD_LEN)}@b.com`).ok).toBe(false);
    expect(parseCoAuthorInput("Alice\n<alice@example.com>").ok).toBe(false);
    expect(parseCoAuthorInput("Alice <alice@example.com> extra").ok).toBe(false);
  });

  it("appends trailers after a blank line and stacks subsequent trailers without duplicates", () => {
    const t1 = "Co-authored-by: Ada Lovelace <ada@example.com>";
    const t2 = "Co-authored-by: Grace Hopper <grace@navy.mil>";

    const once = appendCoAuthorTrailer("feat: add engine", t1);
    expect(once).toBe("feat: add engine\n\nCo-authored-by: Ada Lovelace <ada@example.com>");

    // Duplicate (including case difference) is a no-op.
    expect(appendCoAuthorTrailer(once, t1.toUpperCase())).toBe(once);
    expect(hasCoAuthorTrailer(once, t1)).toBe(true);

    // Second trailer stacks directly below the first without an extra blank line.
    const twice = appendCoAuthorTrailer(once, t2);
    expect(twice).toBe(
      "feat: add engine\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nCo-authored-by: Grace Hopper <grace@navy.mil>",
    );
  });

  it("detects trailer-only messages to protect amend from overwriting the subject", () => {
    expect(isCoAuthorTrailerOnly("")).toBe(false);
    expect(isCoAuthorTrailerOnly("   \n  ")).toBe(false);
    expect(isCoAuthorTrailerOnly("Co-authored-by: Ada <ada@example.com>")).toBe(true);
    expect(
      isCoAuthorTrailerOnly(
        "Co-authored-by: Ada <ada@example.com>\nCo-authored-by: Grace <grace@navy.mil>",
      ),
    ).toBe(true);
    expect(
      isCoAuthorTrailerOnly("fix: keep subject\n\nCo-authored-by: Ada <ada@example.com>"),
    ).toBe(false);
  });
});
