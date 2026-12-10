import { describe, expect, it, vi } from "vitest";
import {
  formatCooldownRemaining,
  formatEntryCountdown,
  formatProviderLabel,
} from "./client";
import { emptyCooldownSnapshot, type CooldownEntry } from "./types";
import { resolveFallbackModel } from "../mavi/handoff";
import { applyLine, emptyThread } from "../mavi/reduce";
import { reopenSessionLedgerOffer, type SessionLedgerOffer } from "../terminal/sessionLedger";

function makeEntry(overrides: Partial<CooldownEntry> = {}): CooldownEntry {
  return {
    id: "cd-1",
    session_kind: "mavi",
    session_id: "thread-1",
    provider: "claude",
    model: "claude-opus-4-6",
    repo_path: "/tmp/repo",
    branch: "feat/oauth-refresh",
    title: "feat/oauth-refresh",
    permission_mode: "acceptEdits",
    native_session_id: "conv-123",
    reason: "rate_limit_event",
    detected_at_ms: 1_700_000_000_000,
    reset_at_ms: 1_700_000_862_000,
    scheduled_resume_at_ms: 1_700_000_862_000,
    stagger_slot: 1,
    stagger_offset_secs: 0,
    status: "queued",
    fallback_eligible: false,
    fallback_target: null,
    last_error: null,
    ...overrides,
  };
}

describe("cooldown policy defaults", () => {
  it("defaults fallback_enabled to false (explicit opt-in)", () => {
    const policy = emptyCooldownSnapshot().policy;
    expect(policy.fallback_enabled).toBe(false);
    expect(policy.fallback_target).toBe("none");
    expect(policy.fallback_threshold_mins).toBe(30);
    expect(policy.fallback_confirmation).toBe("ask");
    expect(policy.sleep_guard_enabled).toBe(true);
    expect(policy.stagger_interval_secs).toBe(15);
  });
});

describe("cooldown formatting", () => {
  it("formats sub-hour countdowns as MM:SS", () => {
    expect(formatCooldownRemaining(0)).toBe("00:00");
    expect(formatCooldownRemaining(5_000)).toBe("00:05");
    expect(formatCooldownRemaining(14 * 60_000 + 22_000)).toBe("14:22");
  });

  it("formats hour+ countdowns as Xh Ym", () => {
    expect(formatCooldownRemaining(3_600_000)).toBe("1h");
    expect(formatCooldownRemaining(2 * 3_600_000 + 10 * 60_000)).toBe("2h 10m");
  });

  it("formats provider labels cleanly", () => {
    expect(formatProviderLabel("claude")).toBe("Claude Code");
    expect(formatProviderLabel("codex")).toBe("Codex");
    expect(formatProviderLabel("agy")).toBe("Antigravity");
    expect(formatProviderLabel("grok")).toBe("Grok");
  });

  it("formats entry countdowns with slot, stagger, fallback, and resuming states", () => {
    const now = 1_700_000_000_000;
    const slot1 = makeEntry({ scheduled_resume_at_ms: now + 14 * 60_000 + 22_000, stagger_slot: 1 });
    expect(formatEntryCountdown(slot1, now)).toBe("Resumes in 14:22 (slot 1)");

    const slot2 = makeEntry({
      scheduled_resume_at_ms: now + 14 * 60_000 + 37_000,
      stagger_slot: 2,
      stagger_offset_secs: 15,
    });
    expect(formatEntryCountdown(slot2, now)).toBe("Resumes in 14:37 (slot 2, +15s stagger)");

    const fallback = makeEntry({
      scheduled_resume_at_ms: now + 2 * 3_600_000 + 10 * 60_000,
      fallback_eligible: true,
    });
    expect(formatEntryCountdown(fallback, now)).toBe("Resumes in 2h 10m · Fallback eligible");

    const resuming = makeEntry({ status: "resuming" });
    expect(formatEntryCountdown(resuming, now)).toBe("Resuming…");
  });
});

describe("fallback model resolution", () => {
  it("maps supported fallback targets to concrete model IDs", () => {
    expect(resolveFallbackModel("codex")).toBe("codex");
    expect(resolveFallbackModel("claude-sonnet")).toBe("claude-sonnet-4-6");
    expect(resolveFallbackModel("claude-haiku")).toBe("claude-haiku-4-5");
    expect(resolveFallbackModel("none")).toBeNull();
    expect(resolveFallbackModel("unknown")).toBeNull();
  });
});

describe("mavi rate_limit_event reduction", () => {
  it("records a Cooldown Queue notice with reset timing", () => {
    const tl = emptyThread();
    applyLine(
      tl,
      JSON.stringify({
        type: "rate_limit_event",
        rate_limit_info: {
          status: "rejected",
          resetsAt: 1_700_001_000,
          rateLimitType: "five_hour",
        },
      }),
    );
    const notices = tl.items.filter((i) => i.kind === "notice");
    expect(notices.length).toBeGreaterThan(0);
    const last = notices[notices.length - 1];
    expect(last.kind).toBe("notice");
    if (last.kind === "notice") {
      expect(last.tone).toBe("warn");
      expect(last.text).toContain("Cooldown Queue");
      expect(last.text).toContain("usage limit");
    }
  });
});

describe("codex session ledger resume offer", () => {
  it("reopens a codex session offer while preserving mode and native_id", async () => {
    const offer: SessionLedgerOffer = {
      row_id: "row-codex-1",
      repo_path: "/tmp/repo",
      repo_name: "repo",
      launcher: "codex",
      label: "Codex fix",
      mode: "edit",
      native_id: "codex-sess-42",
      resumable: true,
      reason: null,
      started_at_ms: 1_700_000_000_000,
      last_seen_ms: 1_700_000_060_000,
      reopened_at_ms: null,
      dismissed_at_ms: null,
      last_error: null,
    };
    const enqueue = vi.fn();
    const res = await reopenSessionLedgerOffer(offer, {
      check: async () => ({ ok: true, offer }),
      mark: async () => undefined,
      enqueue,
      repo: {
        showRepositorySurface: vi.fn(),
        snapshot: () => ({ openTabs: [{ id: "tab-1", path: "/tmp/repo" }], activeTabId: "tab-1" }),
        activateTab: vi.fn(async () => undefined),
        openRepo: vi.fn(async () => true),
        setTerminalOpen: vi.fn(),
      },
    });
    expect(res.reopened).toBe(true);
    expect(enqueue).toHaveBeenCalledWith(
      expect.objectContaining({
        repoPath: "/tmp/repo",
        provider: "codex",
        resume: expect.objectContaining({
          sessionId: "codex-sess-42",
          mode: "edit",
          ledgerRowId: "row-codex-1",
        }),
      }),
    );
  });
});
