<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import {
    freshnessBadge,
    isNoteworthy,
    sessionBadge,
    type FreshnessTone,
  } from "../provenance/badge";
  import type { ProvenanceFreshness } from "../provenance/types";

  let {
    freshness,
    compact = false,
  }: {
    /** Null while the measurement is still in flight, or was never asked for. */
    freshness: ProvenanceFreshness | null;
    /** Dot-only, for dense rows like the branch list. */
    compact?: boolean;
  } = $props();

  const badge = $derived(freshness ? freshnessBadge(freshness) : null);
  const session = $derived(freshness ? sessionBadge(freshness) : null);
  /** Show the separate agent chip whenever a session is present and the primary
   *  badge is not already the unverified-agent state (which names the session itself). */
  const showSessionChip = $derived(
    Boolean(badge && session && badge.kind !== "agent"),
  );
  const compactLabel = $derived(
    badge && showSessionChip && session
      ? `${badge.label} · ${session.label}: ${badge.detail}; ${session.detail}`
      : badge
        ? `${badge.label}: ${badge.detail}`
        : "",
  );
  const compactTitle = $derived(
    badge && showSessionChip && session
      ? `${badge.label} · ${session.label} — ${badge.detail}; ${session.detail}`
      : badge
        ? `${badge.label} — ${badge.detail}`
        : "",
  );

  /**
   * Tone is a property of the claim, never of the kind's name: `unknown` and
   * `unverified` are both muted because neither is an accusation, and `stale`
   * is the warn tone because a decayed verification still is one.
   */
  const DOT: Record<FreshnessTone, string> = {
    good: "bg-ok/80",
    warn: "bg-warn",
    bad: "bg-danger",
    muted: "bg-textMuted/40",
  };

  const CHIP_TONE: Record<FreshnessTone, string> = {
    good: "ok",
    warn: "warn",
    bad: "danger",
    muted: "neutral",
  };
</script>

<!-- Nothing is drawn for a commit we know carries no provenance. In a
     repository that has only just started recording, that is nearly every row,
     and a badge on every row makes the exceptions invisible — the same reason
     BranchHealthDot draws only what needs attention. Every other state,
     including "we could not tell", is worth seeing. -->
{#if badge && isNoteworthy(badge)}
  {#if compact}
    <span
      class="w-1.5 h-1.5 rounded-full shrink-0 {DOT[badge.tone]}"
      role="img"
      aria-label={compactLabel}
      title={compactTitle}
      data-testid="freshness-dot"
      data-kind={badge.kind}
      data-session-attribution={session?.attribution}
    ></span>
  {:else if showSessionChip && session}
    <span class="inline-flex items-center gap-1.5 shrink-0">
      <span
        class="gp-chip shrink-0 whitespace-nowrap"
        data-tone={CHIP_TONE[badge.tone]}
        title={badge.detail}
        data-testid="freshness-badge"
        data-kind={badge.kind}
      >
        {badge.label}
      </span>
      <span
        class="gp-chip shrink-0 whitespace-nowrap"
        data-tone="accent"
        title={session.detail}
        data-testid="session-badge"
        data-attribution={session.attribution}
      >
        {session.label}
      </span>
    </span>
  {:else}
    <span
      class="gp-chip shrink-0 whitespace-nowrap"
      data-tone={CHIP_TONE[badge.tone]}
      title={badge.detail}
      data-testid="freshness-badge"
      data-kind={badge.kind}
    >
      {badge.label}
    </span>
  {/if}
{/if}
