// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import FreshnessBadge from "./FreshnessBadge.svelte";
import type { ProvenanceFreshness, SessionEpisodeNote, VerificationNote } from "../provenance/types";

function verification(verdict = "passed"): VerificationNote {
  return {
    verdict,
    verified_at: 1_788_000_000,
    checked_by: "land-queue",
    task_id: null,
    details: null,
  };
}

function trailerSession(over: Partial<SessionEpisodeNote> = {}): SessionEpisodeNote {
  return {
    session_id: "ses_94a1f",
    actor_kind: "claude-code",
    transcript_path: null,
    created_at: 1_788_000_000,
    summary: null,
    attribution: "recorded_trailer",
    window_ms: null,
    ...over,
  };
}

function payload(over: Partial<ProvenanceFreshness> = {}): ProvenanceFreshness {
  return {
    commit_sha: "a".repeat(40),
    distance: 0,
    confidence: 1,
    is_fresh: true,
    unmeasured_reason: "",
    notes_readable: true,
    verified: true,
    verification: null,
    session: null,
    session_basis: "recorded_trailer",
    session_ambiguous: false,
    landed_on_base: null,
    on_base: null,
    base_oid: null,
    merge_base: null,
    ahead: null,
    behind: null,
    base_relation_reason: "not measured",
    ...over,
  };
}

describe("FreshnessBadge", () => {
  it("renders both verification and orthogonal agent attribution chips for a verified agent commit", () => {
    const { body } = render(FreshnessBadge, {
      props: {
        freshness: payload({
          verification: verification("passed"),
          session: trailerSession(),
        }),
      },
    });
    expect(body).toContain('data-testid="freshness-badge"');
    expect(body).toContain('data-kind="fresh"');
    expect(body).toContain("verified");
    expect(body).toContain('data-testid="session-badge"');
    expect(body).toContain('data-tone="accent"');
    expect(body).toContain('data-attribution="recorded_trailer"');
    expect(body).toContain("agent · claude-code");
  });

  it("includes session attribution in compact dot aria-label and title for BranchList", () => {
    const { body } = render(FreshnessBadge, {
      props: {
        compact: true,
        freshness: payload({
          verification: verification("passed"),
          session: trailerSession(),
        }),
      },
    });
    expect(body).toContain('data-testid="freshness-dot"');
    expect(body).toContain('data-session-attribution="recorded_trailer"');
    expect(body).toContain("verified · agent · claude-code");
    expect(body).toContain("ses_94a1f");
  });

  it("keeps unverified agent commits as a single chip without duplicating session-badge", () => {
    const { body } = render(FreshnessBadge, {
      props: {
        freshness: payload({
          verified: false,
          verification: null,
          session: trailerSession({ actor_kind: "agent" }),
        }),
      },
    });
    expect(body).toContain('data-testid="freshness-badge"');
    expect(body).toContain('data-kind="agent"');
    expect(body).not.toContain('data-testid="session-badge"');
  });

  it("renders nothing for an unverified commit with no session", () => {
    const { body } = render(FreshnessBadge, {
      props: {
        freshness: payload({ verified: false, verification: null, session: null }),
      },
    });
    expect(body).not.toContain("freshness-badge");
    expect(body).not.toContain("session-badge");
  });
});

describe("DiffHistoryGraph hover card session provenance", () => {
  const graphSource = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "DiffHistoryGraph.svelte"),
    "utf8",
  );

  it("renders session actor_kind, session_id, and attribution even when summary is null", () => {
    expect(graphSource).not.toContain("{#if cardFreshness.session?.summary}");
    expect(graphSource).toContain("{#if cardFreshness.session}");
    expect(graphSource).toContain("data-card-session");
    expect(graphSource).toContain("sess.actor_kind");
    expect(graphSource).toContain("sess.session_id");
    expect(graphSource).toContain("{sessionAttributionLabel(sess.attribution)}");
    expect(graphSource).toContain("{#if sess.summary}");
  });
});
