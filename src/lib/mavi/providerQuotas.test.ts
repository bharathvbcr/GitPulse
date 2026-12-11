import { describe, expect, it } from "vitest";
import {
  buildFallbackHandoffPrompt,
  fallbackTargetsFor,
  formatCooldownCountdown,
  providerDisplayName,
  providerRemainingMs,
  resolveThreadRateLimit,
} from "./providerQuotas";
import { maviPrefs } from "./prefs.svelte";
import type { ProviderQuotasSnapshot } from "./types";

function sampleQuotas(overrides?: Partial<ProviderQuotasSnapshot>): ProviderQuotasSnapshot {
  return {
    nowMs: 1_000_000,
    globalPaused: false,
    degradedInMemory: false,
    providers: [
      {
        provider: "claude",
        label: "Claude Code",
        inFlight: 1,
        maxConcurrent: 2,
        consecutive429s: 1,
        cooldownUntilMs: 1_272_000,
        backoffRemainingMs: 272_000,
        queuedCount: 2,
        paused: false,
        autoFallbackEnabled: false,
        lastError: "Usage limit reached",
      },
      {
        provider: "codex",
        label: "Codex",
        inFlight: 0,
        maxConcurrent: 2,
        consecutive429s: 0,
        cooldownUntilMs: null,
        backoffRemainingMs: 0,
        queuedCount: 0,
        paused: false,
        autoFallbackEnabled: false,
        lastError: null,
      },
    ],
    jobs: [
      {
        jobId: "job-1",
        threadKey: "t-1",
        sessionId: "mavi-1",
        provider: "claude",
        model: "sonnet",
        worktreeRoot: "/repo/wt",
        resumeAtMs: 1_272_000,
        attempt: 1,
        maxAttempts: 5,
        status: "scheduled",
        autoResume: true,
        paused: false,
        lastError: "Usage limit reached",
        createdAtMs: 990_000,
        updatedAtMs: 1_000_000,
      },
    ],
    policies: [
      {
        primaryBackend: "claude",
        autoFallbackEnabled: false,
        targets: [
          { backend: "codex", model: "gpt-5.3-codex", label: "Codex (gpt-5.3-codex)" },
          { backend: "claude", model: "haiku", label: "Claude Haiku (haiku)" },
        ],
      },
    ],
    ...overrides,
  };
}

describe("providerQuotas helpers", () => {
  it("formats countdown timers in MM:SS and H:MM:SS", () => {
    expect(formatCooldownCountdown(0)).toBe("00:00");
    expect(formatCooldownCountdown(1_500)).toBe("00:02");
    expect(formatCooldownCountdown(272_000)).toBe("04:32");
    expect(formatCooldownCountdown(3_661_000)).toBe("1:01:01");
  });

  it("maps provider identifiers to human-readable labels", () => {
    expect(providerDisplayName("claude")).toBe("Claude Code");
    expect(providerDisplayName("codex")).toBe("Codex");
    expect(providerDisplayName("acp")).toBe("ACP");
    expect(providerDisplayName("agy")).toBe("Antigravity");
    expect(providerDisplayName("custom")).toBe("custom");
  });

  it("filters out non-Claude fallback targets on remote SSH threads", () => {
    const quotas = sampleQuotas();
    const localTargets = fallbackTargetsFor(quotas, "claude", false);
    expect(localTargets.map((t) => t.backend)).toEqual(["codex", "claude"]);

    const sshTargets = fallbackTargetsFor(quotas, "claude", true);
    expect(sshTargets.map((t) => t.backend)).toEqual(["claude"]);
  });

  it("computes remaining cooldown from absolute cooldownUntilMs", () => {
    const quotas = sampleQuotas();
    const claude = quotas.providers[0]!;
    expect(providerRemainingMs(claude, 1_000_000)).toBe(272_000);
    expect(providerRemainingMs(claude, 1_272_000)).toBe(0);
    expect(providerRemainingMs(claude, 1_300_000)).toBe(0);
  });

  it("restores rate-limit recovery view from persisted scheduler jobs after restart", () => {
    const quotas = sampleQuotas();
    const restored = resolveThreadRateLimit("t-1", "claude", null, quotas, 1_000_000);
    expect(restored).toMatchObject({
      provider: "claude",
      providerLabel: "Claude Code",
      resetAtMs: 1_272_000,
      autoResume: true,
      attempt: 1,
      maxAttempts: 5,
      exhausted: false,
    });
  });

  it("marks exhausted jobs and disables autoResume when paused", () => {
    const quotas = sampleQuotas({
      jobs: [
        {
          jobId: "job-2",
          threadKey: "t-2",
          sessionId: "mavi-2",
          provider: "claude",
          model: "sonnet",
          worktreeRoot: "/repo/wt",
          resumeAtMs: 1_272_000,
          attempt: 5,
          maxAttempts: 5,
          status: "exhausted",
          autoResume: true,
          paused: true,
          lastError: "Retry limit reached",
          createdAtMs: 990_000,
          updatedAtMs: 1_000_000,
        },
      ],
    });
    const view = resolveThreadRateLimit("t-2", "claude", null, quotas, 1_000_000);
    expect(view).toMatchObject({
      autoResume: false,
      exhausted: true,
      attempt: 5,
      maxAttempts: 5,
    });
  });

  it("builds a fallback handoff prompt including worktree context, transcript, and optional draft", () => {
    const prompt = buildFallbackHandoffPrompt({
      fromProvider: "claude",
      title: "Fix auth retry",
      transcript: "User: fix auth\nAssistant: edited auth.ts",
      draft: "Run the remaining tests",
    });
    expect(prompt).toContain("Claude Code hit a usage limit");
    expect(prompt).toContain('Continuing work on "Fix auth retry" in this same worktree');
    expect(prompt).toContain("edited auth.ts");
    expect(prompt).toContain("Run the remaining tests");
  });

  it("defaults automatic cross-provider fallback preference to opt-in (false)", () => {
    expect(maviPrefs.autoFallback).toBe(false);
  });
});
