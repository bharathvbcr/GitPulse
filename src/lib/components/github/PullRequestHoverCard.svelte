<script lang="ts">
  import { FileDiff, GitPullRequest, User } from "@lucide/svelte";
  import { shortHash } from "../../format";
  import { formatAge, hoursToFirstReview, openHours } from "../../github/prVelocity";
  import type { PrHoverState } from "../../github/prDetailCache";
  import { LAYERS } from "../../ui/layers";
  import Skeleton from "../Skeleton.svelte";

  interface Props {
    state: PrHoverState;
    now: number;
    onPointerEnter?: () => void;
    onPointerLeave?: () => void;
  }

  let { state, now, onPointerEnter, onPointerLeave }: Props = $props();

  const CARD_WIDTH = 400;
  const CARD_EST_HEIGHT = 240;
  const VIEWPORT_PAD = 12;

  const position = $derived.by(() => {
    const vw = typeof window !== "undefined" ? window.innerWidth : 1280;
    const vh = typeof window !== "undefined" ? window.innerHeight : 800;
    const width = Math.min(CARD_WIDTH, Math.max(260, vw - VIEWPORT_PAD * 2));
    const anchorHeight = state.anchor.height ?? 36;
    const left = Math.max(VIEWPORT_PAD, Math.min(state.anchor.x, vw - width - VIEWPORT_PAD));
    const belowY = state.anchor.y + anchorHeight + 6;
    const fitsBelow = belowY + CARD_EST_HEIGHT <= vh - VIEWPORT_PAD;
    const top = fitsBelow
      ? belowY
      : Math.max(VIEWPORT_PAD, state.anchor.y - CARD_EST_HEIGHT - 6);
    return { left, top, width };
  });

  function ciTone(status: string): string {
    const s = status.toLowerCase();
    if (s === "success" || s === "passed") return "ok";
    if (s === "failure" || s === "failed" || s === "error") return "danger";
    if (s === "pending" || s === "in_progress") return "warn";
    return "neutral";
  }

  function mergeableTone(mergeable: string): string {
    const m = mergeable.toLowerCase();
    if (m === "mergeable") return "ok";
    if (m === "conflicting") return "danger";
    return "neutral";
  }

  const reviewedAge = $derived(hoursToFirstReview(state.pr));
</script>

<!-- Justified: pointerenter/pointerleave keep the tooltip open while the pointer moves over it; no click or keyboard interaction is attached to the tooltip container. -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  role="tooltip"
  aria-label={`Preview of pull request #${state.pr.number}`}
  data-testid="pr-hover-card"
  class="fixed rounded-xl border border-edge bg-surface text-textPrimary shadow-pop overflow-hidden"
  style="left: {position.left}px; top: {position.top}px; width: {position.width}px; z-index: {LAYERS.TOOLTIP};"
  onpointerenter={onPointerEnter}
  onpointerleave={onPointerLeave}
>
  <div class="bg-background/60 px-3 py-2 space-y-1">
    <div class="flex items-start gap-2">
      <GitPullRequest size={14} class="mt-0.5 shrink-0 text-accent" />
      <div class="min-w-0 flex-1">
        <div class="text-xs font-semibold leading-snug text-textPrimary line-clamp-2">
          #{state.pr.number} {state.pr.title}
        </div>
        <div class="mt-1 flex flex-wrap items-center gap-1.5 font-mono text-micro text-textMuted">
          <span class="truncate">{state.pr.head_ref} → {state.pr.base_ref}</span>
          {#if state.pr.is_draft}
            <span class="gp-chip" data-tone="neutral">draft</span>
          {/if}
          <span class="gp-chip" data-tone={ciTone(state.pr.ci_status)}>CI {state.pr.ci_status}</span>
        </div>
      </div>
    </div>
    <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted font-mono">
      <span>open {formatAge(openHours(state.pr, now))}</span>
      {#if reviewedAge !== null}
        <span class="text-ok">reviewed +{formatAge(reviewedAge)}</span>
      {:else if !state.pr.is_draft}
        <span class="text-warn">awaiting review</span>
      {/if}
      {#if state.pr.review_decision}
        <span>{state.pr.review_decision.toLowerCase().replace(/_/g, " ")}</span>
      {/if}
    </div>
  </div>

  <div class="px-3 py-2 space-y-2 text-micro">
    {#if state.detail.state === "idle" || state.detail.state === "loading"}
      <Skeleton variant="text" count={3} />
    {:else if state.detail.state === "error"}
      <div class="text-danger">{state.detail.error}</div>
    {:else if state.detail.state === "ready"}
      {@const detail = state.detail.value}
      <div class="flex flex-wrap items-center gap-2 font-mono text-textMuted">
        <span class="inline-flex items-center gap-1">
          <User size={11} class="shrink-0" />
          <span>{detail.author || "unknown"}</span>
        </span>
        <span class="inline-flex items-center gap-1">
          <FileDiff size={11} class="shrink-0" />
          <span>{detail.changed_files} {detail.changed_files === 1 ? "file" : "files"}</span>
        </span>
        <span>
          <span class="text-ok">+{detail.additions}</span>
          <span class="mx-0.5">/</span>
          <span class="text-danger">−{detail.deletions}</span>
        </span>
        {#if detail.mergeable}
          <span class="gp-chip" data-tone={mergeableTone(detail.mergeable)}>
            {detail.mergeable.toLowerCase()}
          </span>
        {/if}
        {#if detail.head_oid}
          <span>@{shortHash(detail.head_oid)}</span>
        {/if}
      </div>

      {#if detail.body.trim()}
        <div class="max-h-32 overflow-auto whitespace-pre-wrap font-sans text-xs leading-relaxed text-textPrimary/90">
          {detail.body.trim()}
        </div>
      {:else}
        <div class="italic text-textMuted">No description.</div>
      {/if}
    {/if}
  </div>
</div>
