// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  describeLfsStatus,
  formatTaskMetrics,
  formatTransferBytes,
  lfsForceUnlockConsequence,
  lfsUntrackConsequence,
  nextOperationId,
  parseLfsLocksReport,
  parseLfsStatusReport,
  validateLfsPath,
  validateLfsPattern,
  type RepoTaskProgressEvent,
} from "./lfs";

const event = (over: Partial<RepoTaskProgressEvent>): RepoTaskProgressEvent => ({
  operation_id: "op", kind: "lfs", phase: "download", percent: null, bytes_done: null, bytes_total: null,
  files_done: null, files_total: null, message: "", done: false, cancelled: false, ...over,
});

describe("LFS progress formatting", () => {
  it.each([
    [-1, "0 B"],
    [Number.NaN, "0 B"],
    [1023, "1023 B"],
    [1024, "1.0 KB"],
    [100 * 1024, "100 KB"],
    [1.5 * 1024 ** 2, "1.5 MB"],
    [200 * 1024 ** 2, "200 MB"],
    [1.25 * 1024 ** 3, "1.25 GB"],
  ])("formats %s bytes as %s", (bytes, label) => {
    expect(formatTransferBytes(bytes)).toBe(label);
  });

  it("shows bytes against the total and the file count", () => {
    expect(formatTaskMetrics(event({ bytes_done: 1024, bytes_total: 2048, files_done: 1, files_total: 3, percent: 50 })))
      .toBe("1.0 KB / 2.0 KB · 1 of 3 files");
  });

  it("shows transferred bytes alone when the total is unknown", () => {
    expect(formatTaskMetrics(event({ bytes_done: 2048, bytes_total: 0 }))).toBe("2.0 KB");
  });

  it("falls back to the percentage, and says nothing when there is nothing to say", () => {
    expect(formatTaskMetrics(event({ percent: 40, bytes_done: 0, files_total: 0, files_done: 0 }))).toBe("40%");
    expect(formatTaskMetrics(event({}))).toBe("");
  });

  it("gives each operation a distinct id under its prefix", () => {
    const first = nextOperationId("lfs-pull");
    expect(first).toMatch(/^lfs-pull-[0-9a-z]+-[0-9a-z]+$/);
    expect(nextOperationId("lfs-pull")).not.toBe(first);
  });
});

describe("LFS validators, parsers, and consequence copy", () => {
  it("validates track patterns and rejects flags, colons, control chars, and traversal", () => {
    expect(validateLfsPattern("*.psd")).toBeNull();
    expect(validateLfsPattern("assets/*.bin")).toBeNull();
    for (const bad of ["", "   ", "--lockable", "-v", ":(top)*.psd", "../x.bin", "/abs.bin", "C:\\a.bin", "a\nb"]) {
      expect(validateLfsPattern(bad), `expected error for ${JSON.stringify(bad)}`).not.toBeNull();
    }
  });

  it("validates repo-relative lock paths and rejects flags and traversal", () => {
    expect(validateLfsPath("assets/hero.psd")).toBeNull();
    for (const bad of ["", " ", "--force", ":(literal)a", "../escape.psd", "a\\..\\b.psd", "/etc/passwd"]) {
      expect(validateLfsPath(bad), `expected error for ${JSON.stringify(bad)}`).not.toBeNull();
    }
  });

  it("parses LfsStatusReport and rejects malformed payloads", () => {
    const parsed = parseLfsStatusReport({
      installed: true,
      version: "git-lfs/3.5.1",
      rules: [{ pattern: "*.psd", source: ".gitattributes", lockable: true }],
      files: [{ path: "hero.psd", oid: "abc", downloaded: true, size: "1.2 MB" }],
      files_truncated: false,
      total_files: 1,
    });
    expect(parsed.installed).toBe(true);
    expect(parsed.rules).toHaveLength(1);
    expect(parsed.files[0].downloaded).toBe(true);
    expect(describeLfsStatus(parsed)).toBe("1 pattern · 1 file");
    expect(describeLfsStatus({ ...parsed, installed: false })).toBe("git-lfs unavailable");

    expect(() => parseLfsStatusReport(null)).toThrow("Git LFS status was not readable.");
    expect(() => parseLfsStatusReport({ installed: "yes" })).toThrow("Git LFS status was not readable.");
  });

  it("parses LfsLocksReport and rejects malformed payloads", () => {
    const parsed = parseLfsLocksReport({
      installed: true,
      locks: [{ id: "42", path: "hero.psd", owner: "Alice", locked_at: "2026-01-01T00:00:00Z" }],
      truncated: true,
      total: 501,
    });
    expect(parsed.locks).toHaveLength(1);
    expect(parsed.truncated).toBe(true);
    expect(parsed.total).toBe(501);

    expect(() => parseLfsLocksReport({})).toThrow("Git LFS locks list was not readable.");
  });

  it("formats destructive consequence messages for untrack and force unlock", () => {
    expect(lfsUntrackConsequence("*.psd")).toContain("*.psd");
    expect(lfsUntrackConsequence("*.psd")).toContain(".gitattributes");
    expect(lfsForceUnlockConsequence("assets/hero.psd")).toContain("assets/hero.psd");
    expect(lfsForceUnlockConsequence("assets/hero.psd")).toContain("Force-unlocks");
  });
});
