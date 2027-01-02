// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { appVersion } from "./app-version.mjs";
import { extractNotes, main, normalizeTag } from "./release-notes.mjs";
import { MAX_RELEASE_NOTES_BYTES, withSigningNotice } from "./release-state.mjs";

const CHANGELOG_PATH = fileURLToPath(new URL("../CHANGELOG.md", import.meta.url));

const CHANGELOG = `# Changelog

## [Unreleased]

- pending work

## [1.2.0] - 2026-01-05

### Added

- a thing

## [1.1.0] - 2025-12-01

### Fixed

- another thing

[1.2.0]: https://github.com/o/r/compare/v1.1.0...v1.2.0
`;

describe("release notes extraction", () => {
  it("accepts a tag with or without the leading v and rejects non-release headings", () => {
    expect(normalizeTag("v1.2.0")).toBe("1.2.0");
    expect(normalizeTag("1.2.0")).toBe("1.2.0");
    expect(normalizeTag("v0.2.0-beta.2")).toBe("0.2.0-beta.2");
    expect(() => normalizeTag("  ")).toThrow();
    expect(() => normalizeTag("Unreleased")).toThrow(/not a valid release version/);
    expect(() => normalizeTag("v1.2.0-rc.1")).toThrow(/not a valid release version/);
    expect(main(["--tag", "Unreleased"])).toBe(2);
  });

  it("returns only the requested version's section", () => {
    const result = extractNotes(CHANGELOG, "v1.2.0");
    expect(result.found).toBe(true);
    if (!result.found) return;
    expect(result.date).toBe("2026-01-05");
    expect(result.body).toContain("- a thing");
    // the next release's content must not bleed in
    expect(result.body).not.toContain("another thing");
    expect(result.body).not.toContain("pending work");
  });

  it("strips the trailing link-reference footer from the last section", () => {
    const result = extractNotes(CHANGELOG, "1.1.0");
    expect(result.found).toBe(true);
    if (!result.found) return;
    expect(result.body).not.toContain("https://github.com");
    expect(result.body).toContain("another thing");
  });

  it("reports a tag with no section rather than returning empty notes", () => {
    const result = extractNotes(CHANGELOG, "v9.9.9");
    expect(result.found).toBe(false);
    if (result.found) return;
    expect(result.versions).toContain("1.2.0");
  });

  it("treats a heading with an empty body as missing", () => {
    const result = extractNotes("# C\n\n## [2.0.0] - 2026-02-02\n\n## [1.0.0] - 2026-01-01\n\n- real\n", "2.0.0");
    expect(result.found).toBe(false);
  });

  it("exits 1 for an absent tag and 2 for unusable input", () => {
    // A release must fail rather than publish notes that silently vanished.
    expect(main(["--tag", "v9.9.9"])).toBe(1);
    expect(main([])).toBe(2);
    expect(main(["--tag", "v1.0.0", "--changelog", "/nonexistent/CHANGELOG.md"])).toBe(2);
    expect(main(["--bogus", "x"])).toBe(2);
  });

  it("matches the repository's own changelog for a released tag", () => {
    expect(main(["--tag", "v0.0.3"])).toBe(0);
  });

  it("extracts the very large v0.0.5 section whole, including the language-mix fix", () => {
    // Pinned to v0.0.5 on purpose: this is the biggest section the changelog
    // has ever carried, and it is the size regression this exercises. It is
    // NOT a check on the release being shipped — see the derived test below.
    const changelog = readFileSync(CHANGELOG_PATH, "utf8");
    const result = extractNotes(changelog, "v0.0.5");
    expect(result.found).toBe(true);
    if (!result.found) return;
    expect(result.body).toContain("Language mix was ordered by category, not by share");
    expect(result.body).toContain("Release notes for this tag would have failed to publish");
    expect(result.body.length).toBeGreaterThan(48_000);
  });

  it("has notes for the version this tree is about to ship", () => {
    // The tag a release builds is `v${package.json version}`, so this is the
    // one section whose absence stops a release — and the one a hardcoded
    // version can never keep pointing at. Deriving it means the check follows
    // every bump instead of silently going on asserting about an old release.
    const version = appVersion();
    const result = extractNotes(readFileSync(CHANGELOG_PATH, "utf8"), `v${version}`);
    expect(result.found, `CHANGELOG.md has no [${version}] section with a body`).toBe(true);
    if (!result.found) return;
    expect(result.body.trim().length).toBeGreaterThan(0);
  });

  it("keeps the notes of this version within what a release takes", () => {
    // The release refuses longer notes in its last stage, after every installer
    // is built. Shorten the section here instead.
    const result = extractNotes(readFileSync(CHANGELOG_PATH, "utf8"), `v${appVersion()}`);
    if (!result.found) throw new Error("no section for this version");
    const notes = withSigningNotice(result.body, "unsigned");
    expect(Buffer.byteLength(notes)).toBeLessThanOrEqual(MAX_RELEASE_NOTES_BYTES);
  });

  it("normalizes Windows CRLF line endings in changelog without corrupting the body", () => {
    const crlf = CHANGELOG.replace(/\n/g, "\r\n");
    const result = extractNotes(crlf, "v1.2.0");
    expect(result.found).toBe(true);
    if (!result.found) return;
    expect(result.body).not.toContain("\r");
    expect(result.body).toContain("- a thing");
  });
});
