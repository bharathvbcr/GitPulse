// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { formatTaskMetrics, formatTransferBytes, nextOperationId, type RepoTaskProgressEvent } from "./lfs";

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
