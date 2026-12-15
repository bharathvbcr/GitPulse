import { describe, expect, it } from "vitest";
import {
  formatTaskMetrics,
  formatTransferBytes,
  nextOperationId,
  taskHeadline,
  validateLfsPatternInput,
  type RepoTaskProgressEvent,
} from "./lfs";

function makeProgress(extra: Partial<RepoTaskProgressEvent> = {}): RepoTaskProgressEvent {
  return {
    operation_id: "op-1",
    kind: "lfs_pull",
    phase: "Downloading LFS objects",
    percent: null,
    bytes_done: null,
    bytes_total: null,
    files_done: null,
    files_total: null,
    message: "",
    done: false,
    cancelled: false,
    ...extra,
  };
}

describe("formatTransferBytes", () => {
  it("formats bytes, kilobytes, megabytes, and gigabytes cleanly", () => {
    expect(formatTransferBytes(0)).toBe("0 B");
    expect(formatTransferBytes(512)).toBe("512 B");
    expect(formatTransferBytes(1536)).toBe("1.5 KB");
    expect(formatTransferBytes(42.5 * 1024 * 1024)).toBe("42.5 MB");
    expect(formatTransferBytes(2.5 * 1024 * 1024 * 1024)).toBe("2.50 GB");
  });

  it("handles negative or non-finite values safely", () => {
    expect(formatTransferBytes(-10)).toBe("0 B");
    expect(formatTransferBytes(Number.NaN)).toBe("0 B");
  });
});

describe("formatTaskMetrics", () => {
  it("combines bytes and file counters when both are present", () => {
    const label = formatTaskMetrics(
      makeProgress({
        bytes_done: 42 * 1024 * 1024,
        bytes_total: 120 * 1024 * 1024,
        files_done: 4,
        files_total: 12,
      }),
    );
    expect(label).toBe("42.0 MB / 120 MB · 4 of 12 files");
  });

  it("falls back to percent when byte and file counters are absent", () => {
    expect(formatTaskMetrics(makeProgress({ percent: 64 }))).toBe("64%");
  });
});

describe("taskHeadline", () => {
  it("returns descriptive headlines for known streaming task kinds", () => {
    expect(taskHeadline("lfs_pull", "")).toContain("Pulling LFS");
    expect(taskHeadline("lfs_fetch", "")).toContain("Fetching LFS");
    expect(taskHeadline("lfs_prune", "")).toContain("Pruning");
    expect(taskHeadline("submodule_add", "")).toContain("Adding submodule");
    expect(taskHeadline("submodule_update_remote", "")).toContain("remote");
    expect(taskHeadline("unknown", "Custom phase")).toBe("Custom phase");
  });
});

describe("validateLfsPatternInput", () => {
  it("accepts normal glob patterns and rejects empty or flag-like values", () => {
    expect(validateLfsPatternInput("*.psd")).toBeNull();
    expect(validateLfsPatternInput("assets/**/*.glb")).toBeNull();
    expect(validateLfsPatternInput("   ")).toBeTruthy();
    expect(validateLfsPatternInput("--lockable")).toBeTruthy();
    expect(validateLfsPatternInput("a".repeat(257))).toBeTruthy();
  });
});

describe("nextOperationId", () => {
  it("includes the prefix and generates distinct ids", () => {
    const a = nextOperationId("lfs-pull");
    const b = nextOperationId("lfs-pull");
    expect(a.startsWith("lfs-pull-")).toBe(true);
    expect(a).not.toBe(b);
  });
});
