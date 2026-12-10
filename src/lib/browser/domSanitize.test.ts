import { describe, expect, it } from "vitest";
import { sanitizeDomInline, sanitizePathInline } from "./domSanitize";

describe("domSanitize", () => {
  it("strips ASCII C0, DEL, and C1 control characters from inline text and paths", () => {
    const dirty = "hello\x00\x07\x1b[31mworld\x7f\x80\x85\x9b31m\x9d0;title\x9f!";
    expect(sanitizeDomInline(dirty, 200)).toBe("hello [31mworld 31m 0;title !");
    expect(sanitizeDomInline(dirty, 200)).not.toMatch(/[\x00-\x1f\x7f-\x9f]/);

    const dirtyPath = "/tmp/\x00crop\x1b\x7f\x9b\x9f-1.png\n";
    expect(sanitizePathInline(dirtyPath)).toBe("/tmp/crop-1.png");
    expect(sanitizePathInline(dirtyPath)).not.toMatch(/[\x00-\x1f\x7f-\x9f]/);
  });

  it("collapses whitespace and bounds inline text to maxChars", () => {
    expect(sanitizeDomInline("  a\r\n\tb   c  ", 200)).toBe("a b c");
    expect(sanitizeDomInline("abcdef", 3)).toBe("abc");
  });
});
