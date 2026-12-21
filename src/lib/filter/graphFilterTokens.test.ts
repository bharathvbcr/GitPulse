// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  formatFilterValue,
  getActivePickaxe,
  parseGraphFilterTokens,
  setFilterTokenValue,
  setPickaxeFilter,
  stripInertGrepFlags,
  toggleFilterFlag,
} from "./graphFilterTokens";

describe("graphFilterTokens", () => {
  it("parses quoted values and pushdown flags without losing spaces", () => {
    const query =
      'author:"Jane Doe" path:"src/auth/" grep:"auth token" grep-regex grep-case invert-grep since:2026-01-01 until:"2026-06-30" no-merges first-parent -S:"foo bar" freeword';
    const parsed = parseGraphFilterTokens(query);
    expect(parsed).toEqual({
      noMerges: true,
      firstParent: true,
      since: "2026-01-01",
      until: "2026-06-30",
      grep: "auth token",
      grepRegex: true,
      grepCase: true,
      invertGrep: true,
      pickaxeString: "foo bar",
      pickaxeRegex: "",
    });
  });

  it("round-trips quoted values with spaces and embedded double quotes", () => {
    const updated = setFilterTokenValue('author:"Jane Doe" oauth', "grep:", 'auth "v2" token');
    expect(updated).toBe('author:"Jane Doe" oauth grep:"auth \\"v2\\" token"');
    expect(parseGraphFilterTokens(updated).grep).toBe('auth "v2" token');
    expect(formatFilterValue("simple")).toBe("simple");
    expect(formatFilterValue("two words")).toBe('"two words"');
  });

  it("toggles grep-regex, grep-case, and invert-grep without disturbing other tokens", () => {
    const base = 'author:"Jane Doe" path:src/ grep:"auth token" oauth';
    const withRegex = toggleFilterFlag(base, "grep-regex");
    expect(withRegex).toBe(`${base} grep-regex`);
    const withCase = toggleFilterFlag(withRegex, "grep-case");
    expect(withCase).toBe(`${base} grep-regex grep-case`);
    const withInvert = toggleFilterFlag(withCase, "invert-grep");
    expect(withInvert).toBe(`${base} grep-regex grep-case invert-grep`);

    const withoutCase = toggleFilterFlag(withInvert, "grep-case");
    expect(withoutCase).toBe(`${base} grep-regex invert-grep`);
    expect(parseGraphFilterTokens(withoutCase)).toMatchObject({
      grep: "auth token",
      grepRegex: true,
      grepCase: false,
      invertGrep: true,
    });
  });

  it("switches between -S: and -G: pickaxe without disturbing author, path, or free text", () => {
    const base = 'author:"Jane Doe" path:src/api/ oauth';
    const withString = setPickaxeFilter(base, "string", "MAGIC_TOKEN");
    expect(withString).toBe('author:"Jane Doe" path:src/api/ oauth -S:MAGIC_TOKEN');
    expect(getActivePickaxe(withString)).toEqual({ mode: "string", value: "MAGIC_TOKEN" });

    const switchedToRegex = setPickaxeFilter(withString, "regex", "compute_[0-9]+");
    expect(switchedToRegex).toBe('author:"Jane Doe" path:src/api/ oauth -G:compute_[0-9]+');
    expect(getActivePickaxe(switchedToRegex)).toEqual({ mode: "regex", value: "compute_[0-9]+" });

    const withSpaces = setPickaxeFilter(switchedToRegex, "string", "foo bar");
    expect(withSpaces).toBe('author:"Jane Doe" path:src/api/ oauth -S:"foo bar"');
    expect(parseGraphFilterTokens(withSpaces).pickaxeString).toBe("foo bar");
    expect(parseGraphFilterTokens(withSpaces).pickaxeRegex).toBe("");

    const cleared = setPickaxeFilter(withSpaces, "string", "");
    expect(cleared).toBe(base);
  });

  it("replaces short S:/G: aliases cleanly when updating pickaxe", () => {
    const next = setPickaxeFilter("author:alice S:old_needle", "regex", "new_pat");
    expect(next).toBe("author:alice -G:new_pat");
  });

  it("strips standalone grep mode flags when no free text, grep:, or author: is present", () => {
    expect(stripInertGrepFlags("")).toBe("");
    expect(stripInertGrepFlags("   ")).toBe("");
    expect(stripInertGrepFlags("grep-regex")).toBe("");
    expect(stripInertGrepFlags("grep-case")).toBe("");
    expect(stripInertGrepFlags("invert-grep")).toBe("");
    expect(stripInertGrepFlags("grep-regex grep-case invert-grep")).toBe("");
    expect(stripInertGrepFlags("no-merges grep-case path:src/ feat: -S:needle")).toBe(
      "no-merges path:src/ feat: -S:needle",
    );
    expect(stripInertGrepFlags("grep: author: grep-regex")).toBe("grep: author:");
  });

  it("preserves grep mode flags when free text, grep:, or author: is present", () => {
    expect(stripInertGrepFlags("OAuth grep-case")).toBe("OAuth grep-case");
    expect(stripInertGrepFlags("oauth grep-regex invert-grep")).toBe(
      "oauth grep-regex invert-grep",
    );
    expect(stripInertGrepFlags('grep:"auth token" grep-regex')).toBe(
      'grep:"auth token" grep-regex',
    );
    expect(stripInertGrepFlags("author:Alice grep-case")).toBe("author:Alice grep-case");
  });
});
