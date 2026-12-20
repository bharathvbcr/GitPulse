// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { NOTES_MAX_BYTES, capNotes, nightlyNotes, notesFor, parseAnnotation, parseArgs, plainText, readTagAnnotation } from "./release-inputs.mjs";

describe("parseAnnotation", () => {
  it("reads the three lines, ignoring everything else in the tag message", () => {
    expect(parseAnnotation("Release 0.3.0\n\nWaylode-Min-Supported: 0.2.0\nWaylode-Critical: true\nWaylode-Rollout: 10\n")).toEqual({ minSupported: "0.2.0", critical: true, rollout: 10 });
    expect(parseAnnotation("just a message")).toEqual({ minSupported: null, critical: false, rollout: null });
    expect(parseAnnotation("waylode-critical: false\r\nwaylode-rollout: 0\r\n")).toEqual({ minSupported: null, critical: false, rollout: 0 });
  });

  it.each([
    ["Waylode-Critical: yes", /must be true or false/],
    ["Waylode-Rollout: 101", /integer 0-100/],
    ["Waylode-Rollout: -1", /integer 0-100/],
    ["Waylode-Rollout: 10.5", /integer 0-100/],
    ["Waylode-Min-Supported: latest", /not a release version/],
    ["Waylode-Critical: true\nWaylode-Critical: false", /repeats Waylode-Critical/],
    ["Waylode-Unknown: 1", /unknown release annotation/],
  ])("refuses %j rather than guessing", (text, message) => {
    expect(() => parseAnnotation(text)).toThrow(message);
  });
});

describe("readTagAnnotation", () => {
  const git = (stdout: string, status = 0) => () => ({ status, stdout });
  it("reads an annotated tag, and gives the defaults for a lightweight tag (whose contents are the commit message)", () => {
    expect(readTagAnnotation("v1.0.0", git("tag\nWaylode-Critical: true\n"))).toEqual({ minSupported: null, critical: true, rollout: null });
    expect(readTagAnnotation("v1.0.0", git("commit\nWaylode-Critical: true\n"))).toEqual({ minSupported: null, critical: false, rollout: null });
  });
  it("ignores annotations on a nightly, and fails when the tag cannot be read", () => {
    expect(readTagAnnotation("nightly-20261202", () => { throw new Error("must not run git"); })).toEqual({ minSupported: null, critical: false, rollout: null });
    expect(() => readTagAnnotation("v1.0.0", git("", 1))).toThrow(/could not read tag/);
    expect(() => readTagAnnotation("v1.0.0", git(""))).toThrow(/not in this clone/);
  });
});

describe("notes", () => {
  const changelog = "# Changelog\n\n## [0.3.0] - 2026-12-01\n\n### Added\n\n- **Faster** startup, see [docs](https://example.com)\n\n## [0.2.0] - 2026-11-01\n\n- old\n";
  it("takes the changelog section as plain text, else the release body, else a nightly's default; stable with neither fails", () => {
    expect(notesFor({ version: "0.3.0", changelog })).toEqual({ notes: "Added\n\n- Faster startup, see docs (https://example.com)", source: "changelog" });
    expect(notesFor({ version: "0.4.0", changelog, body: "From the **body**" })).toEqual({ notes: "From the body", source: "release-body" });
    expect(notesFor({ version: "0.3.1-nightly.20261202" })).toEqual({ notes: nightlyNotes("0.3.1-nightly.20261202"), source: "nightly-default" });
    expect(() => notesFor({ version: "0.4.0", changelog, body: "  " })).toThrow(/no release notes/);
    expect(() => notesFor({ version: "0.4.0-beta.1" })).toThrow(/no release notes/);
  });

  it("caps at 8 KB of UTF-8 on a character boundary", () => {
    expect(NOTES_MAX_BYTES).toBe(8192);
    const text = "é".repeat(5000); // 2 bytes each
    const capped = capNotes(text);
    expect(Buffer.byteLength(capped)).toBe(8192);
    expect(capped).toBe("é".repeat(4096));
    const emoji = capNotes("a" + "😀".repeat(3000)); // 4 bytes each: 8191 bytes max after "a"
    expect(Buffer.byteLength(emoji)).toBeLessThanOrEqual(8192);
    expect(emoji.endsWith("😀")).toBe(true);
    expect(emoji).not.toMatch(/[\ud800-\udbff]$/);
    expect(capNotes("short")).toBe("short");
    expect(Buffer.byteLength(notesFor({ version: "0.3.0", changelog: `## [0.3.0] - 2026-12-01\n\n${"x".repeat(20000)}\n` }).notes)).toBe(8192);
  });

  it("strips markdown to plain text", () => {
    expect(plainText("## Title\n\n__bold__ and `code`  \n\n\n\n- item")).toBe("Title\n\nbold and code\n\n- item");
  });
});

describe("arguments", () => {
  it("needs a tag and a version", () => {
    expect(parseArgs(["--tag", "v1.0.0", "--version", "1.0.0"])).toMatchObject({ tag: "v1.0.0", version: "1.0.0" });
    expect(() => parseArgs(["--tag", "v1.0.0"])).toThrow(/--version is required/);
    expect(() => parseArgs(["--version", "1.0.0"])).toThrow(/--tag is required/);
    expect(() => parseArgs(["--x", "1"])).toThrow(/unknown argument/);
  });
});
