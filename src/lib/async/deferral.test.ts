// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Contract: the deferral marker is the backend's, read from the Rust source
 * rather than written down twice. A drifted marker would turn every deferral
 * back into an ERROR toast and an immediate retry.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  DEFERRED_UNDER_LOAD_MARKER,
  MAX_DEFERRED_RETRIES,
  deferredRetryDelayMs,
  isDeferredUnderLoad,
  jitteredDelayMs,
  jitteredRetryDelayMs,
  outcomeUnknown,
  RETRY_JITTER,
  RUN_TIMEOUT_MARKER,
  SLOT_WAIT_SUFFIX,
} from "./deferral";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const processGate = readFileSync(
  join(repoRoot, "src-tauri", "src", "engine", "process", "gate.rs"),
  "utf8",
);

describe("deferred-under-load marker", () => {
  it("matches DEFERRED_MARKER in the Rust spawn gate", () => {
    const match = processGate.match(/const DEFERRED_MARKER:\s*&str\s*=\s*"([^"]*)"\s*;/);
    expect(match, "DEFERRED_MARKER declaration not found in src-tauri/src/engine/process/gate.rs").not
      .toBeNull();
    expect(DEFERRED_UNDER_LOAD_MARKER).toBe(match?.[1]);
  });

  it("reads the timeout marker and slot-wait suffix from the Rust source", () => {
    const marker = processGate.match(/const TIMEOUT_MARKER:\s*&str\s*=\s*"([^"]*)"\s*;/);
    const suffix = processGate.match(/const SLOT_WAIT_SUFFIX:\s*&str\s*=\s*"([^"]*)"\s*;/);
    expect(marker, "TIMEOUT_MARKER declaration not found in engine/process/gate.rs").not.toBeNull();
    expect(suffix, "SLOT_WAIT_SUFFIX declaration not found in engine/process/gate.rs").not.toBeNull();
    expect(RUN_TIMEOUT_MARKER).toBe(marker?.[1]);
    expect(SLOT_WAIT_SUFFIX).toBe(suffix?.[1]);
  });

  it("calls a write's outcome unknown only when it started and hit its deadline", () => {
    expect(outcomeUnknown("gh timed out after 90s")).toBe(true);
    expect(outcomeUnknown("gh timed out after 90.000s waiting for a process slot")).toBe(false);
    expect(outcomeUnknown("gh deferred under load after 2.000s: the git spawn rate limit admitted nothing sooner")).toBe(false);
    expect(outcomeUnknown("gh cancelled before spawn")).toBe(false);
    expect(outcomeUnknown("gh: To get started with GitHub CLI, please run: gh auth login")).toBe(false);
    expect(outcomeUnknown("")).toBe(false);
  });

  it("recognises a gate deferral and nothing that merely times out", () => {
    expect(
      isDeferredUnderLoad(
        "git status deferred under load after 2.013s: the git spawn rate limit admitted nothing sooner",
      ),
    ).toBe(true);
    expect(isDeferredUnderLoad("git status timed out after 90.000s waiting for a process slot")).toBe(
      false,
    );
    expect(isDeferredUnderLoad("git status timed out after 90s")).toBe(false);
  });

  it("never retries inside the gate's 2 s queue budget, and stays bounded", () => {
    const delays = Array.from({ length: MAX_DEFERRED_RETRIES + 3 }, (_, i) =>
      deferredRetryDelayMs(i + 1),
    );
    expect(delays[0]).toBeGreaterThan(2_000);
    for (let i = 1; i < delays.length; i += 1) {
      expect(delays[i]).toBeGreaterThanOrEqual(delays[i - 1]);
    }
    expect(Math.max(...delays)).toBe(30_000);
    expect(deferredRetryDelayMs(0)).toBe(deferredRetryDelayMs(1));
  });

  it("jitters only upward, within its bound, whatever the random source says", () => {
    for (let attempt = 1; attempt <= MAX_DEFERRED_RETRIES; attempt += 1) {
      const base = deferredRetryDelayMs(attempt);
      for (const draw of [0, 0.3, 0.999999, 1, -5, 7, Number.NaN, Number.POSITIVE_INFINITY]) {
        const delay = jitteredRetryDelayMs(attempt, () => draw);
        expect(delay, `attempt ${attempt}, draw ${draw}`).toBeGreaterThanOrEqual(base);
        expect(delay, `attempt ${attempt}, draw ${draw}`).toBeLessThanOrEqual(
          Math.round(base * (1 + RETRY_JITTER)),
        );
        expect(Number.isInteger(delay)).toBe(true);
      }
      expect(jitteredRetryDelayMs(attempt, () => 0)).toBe(base);
    }
    // The first retry still clears the gate's 2 s queue budget.
    expect(jitteredRetryDelayMs(1, () => 0)).toBeGreaterThan(2_000);
  });

  it("spreads any wait it is given across the jitter, and is the deferral path's own", () => {
    const spread = [0, 0.25, 0.5, 0.75, 1].map((draw) => jitteredDelayMs(1_000, () => draw));
    expect(spread).toEqual([1_000, 1_125, 1_250, 1_375, 1_500]);
    expect(jitteredDelayMs(1_000, () => Number.NaN)).toBe(1_000);
    expect(jitteredDelayMs(1_000, () => 9)).toBe(1_500);
    for (let attempt = 1; attempt <= MAX_DEFERRED_RETRIES; attempt += 1) {
      expect(jitteredRetryDelayMs(attempt, () => 0.4)).toBe(
        jitteredDelayMs(deferredRetryDelayMs(attempt), () => 0.4),
      );
    }
  });
});
