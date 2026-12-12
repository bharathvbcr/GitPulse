import { describe, expect, it } from "vitest";
import {
  computeProviderRemainingMs,
  formatCountdown,
  formatJitter,
  providerDisplayName,
  rateGovernorStore,
  type RateGovernorSnapshot,
} from "./rateGovernorStore.svelte";

describe("rateGovernorStore helpers", () => {
  it("formats countdown durations cleanly", () => {
    expect(formatCountdown(0)).toBe("00:00");
    expect(formatCountdown(4_200)).toBe("00:05");
    expect(formatCountdown(14 * 60_000 + 22_000)).toBe("14:22");
    expect(formatCountdown(3_661_000)).toBe("1:01:01");
  });

  it("formats provider display names and jitter labels", () => {
    expect(providerDisplayName("claude")).toBe("Claude");
    expect(providerDisplayName("codex")).toBe("Codex");
    expect(providerDisplayName("gemini")).toBe("Gemini");
    expect(formatJitter(4_000)).toBe("+4s jitter");
  });

  it("computes remaining cooldown from wall-clock resetAtMs or snapshot elapsed time", () => {
    const base = 1_765_320_000_000;
    expect(
      computeProviderRemainingMs(
        {
          provider: "claude",
          inFlight: 0,
          maxConcurrent: 2,
          consecutive429s: 1,
          backoffRemainingMs: 60_000,
          resetAtMs: base + 90_000,
          autoResumeEnabled: true,
          lastReason: null,
          queued: [],
        },
        base,
        base + 30_000,
      ),
    ).toBe(60_000);

    expect(
      computeProviderRemainingMs(
        {
          provider: "codex",
          inFlight: 0,
          maxConcurrent: 2,
          consecutive429s: 1,
          backoffRemainingMs: 50_000,
          resetAtMs: null,
          autoResumeEnabled: true,
          lastReason: null,
          queued: [],
        },
        base,
        base + 20_000,
      ),
    ).toBe(30_000);
  });

  it("tracks queued Mavi and Terminal sessions with 1-based queue ranks", () => {
    const now = Date.now();
    const snap: RateGovernorSnapshot = {
      generatedAtMs: now,
      providers: [
        {
          provider: "claude",
          inFlight: 0,
          maxConcurrent: 2,
          consecutive429s: 1,
          backoffRemainingMs: 120_000,
          resetAtMs: now + 120_000,
          autoResumeEnabled: true,
          lastReason: "Claude 5-hour usage limit",
          queued: [
            {
              sessionId: "mavi-1",
              provider: "claude",
              kind: "mavi",
              label: "Refactor auth",
              subtitle: "GitPulse",
              queuedAtMs: now,
              scheduledResumeAtMs: now + 120_000,
              jitterMs: 0,
              autoResume: true,
              attempts: 0,
              maxAttempts: 3,
              status: "queued",
              promptIdle: true,
              lastError: null,
            },
            {
              sessionId: "term-2",
              provider: "claude",
              kind: "terminal",
              label: "claude-cli",
              subtitle: "feature/auth",
              queuedAtMs: now,
              scheduledResumeAtMs: now + 124_000,
              jitterMs: 4_000,
              autoResume: true,
              attempts: 0,
              maxAttempts: 3,
              status: "queued",
              promptIdle: true,
              lastError: null,
            },
          ],
        },
      ],
    };

    rateGovernorStore.applySnapshot(snap);
    expect(rateGovernorStore.hasActiveCooldownOrQueue).toBe(true);
    expect(rateGovernorStore.totalQueued).toBe(2);

    const maviLookup = rateGovernorStore.queuedItemForSession("mavi-1");
    expect(maviLookup?.rank).toBe(1);
    expect(maviLookup?.item.kind).toBe("mavi");

    const termLookup = rateGovernorStore.queuedItemForSession("term-2");
    expect(termLookup?.rank).toBe(2);
    expect(termLookup?.item.jitterMs).toBe(4_000);

    expect(rateGovernorStore.queuedItemForSession("unknown")).toBeNull();

    // Reset store cleanly
    rateGovernorStore.applySnapshot({ generatedAtMs: 0, providers: [] });
    expect(rateGovernorStore.hasActiveCooldownOrQueue).toBe(false);
  });

  it("ignores null or malformed snapshots without breaking derived getters", () => {
    rateGovernorStore.applySnapshot({ generatedAtMs: 0, providers: [] });
    rateGovernorStore.applySnapshot(null);
    rateGovernorStore.applySnapshot(undefined);
    rateGovernorStore.applySnapshot({} as RateGovernorSnapshot);

    expect(rateGovernorStore.providers).toEqual([]);
    expect(rateGovernorStore.hasActiveCooldownOrQueue).toBe(false);
    expect(rateGovernorStore.primaryProvider).toBeNull();
    expect(rateGovernorStore.totalQueued).toBe(0);
  });
});
