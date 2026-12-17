<script lang="ts">
  /**
   * Right-aligned per-hunk DevMap summary pills rendered inside a diff hunk header.
   *
   * Preserves lower-bound honesty: whenever `complete` is false, `unattributed`
   * is non-empty, or `walk_incomplete` is set, counts carry a `≥` lower-bound
   * prefix and/or an amber coverage-gap badge naming the exact `UnattributedReason`.
   */
  import { nodeLabel } from "../codeintel/codeMap";
  import { unattributedBadgeLabel } from "../codeintel/hunkImpact";
  import type { CodeintelHunkImpactItem } from "../codeintel/types";

  let {
    item,
    expanded = false,
    onToggle,
    testId = "hunk-impact-strip",
  }: {
    item: CodeintelHunkImpactItem;
    expanded?: boolean;
    onToggle?: () => void;
    testId?: string;
  } = $props();

  const isFileFallback = $derived(item.basis_mode === "file_fallback");
  const isWorkingTreeApprox = $derived(item.basis_mode === "uncommitted_approximation");
  const qualified = $derived(
    !isFileFallback &&
      !isWorkingTreeApprox &&
      (!item.complete || item.unattributed.length > 0 || Boolean(item.walk_incomplete)),
  );

  const primarySeed = $derived(item.seeds[0] ?? null);
  const primarySeedLabel = $derived(
    primarySeed ? nodeLabel(primarySeed.qualified_name).symbol : null,
  );
  const extraSeeds = $derived(Math.max(0, item.seeds.length - 1));
  const primaryUnattributed = $derived(item.unattributed[0] ?? null);
  const callerCount = $derived(item.direct_callers);
  const testCount = $derived(item.affected_tests.length);
  const prefix = $derived(qualified ? "≥" : "");

  const signalTone = $derived.by(() => {
    switch (item.test_signal) {
      case "changed":
        return "border-ok/35 text-ok bg-ok/10";
      case "stale":
      case "none":
        return "border-warn/35 text-warn bg-warn/10";
      default:
        return "border-edge text-textMuted bg-background/60";
    }
  });
</script>

<span
  class="flex flex-wrap items-center justify-end gap-1 font-sans text-micro"
  data-testid={testId}
>
  {#if primarySeedLabel}
    <button
      type="button"
      class="cursor-pointer rounded border border-edge bg-background px-1.5 py-0.5 font-mono text-micro text-accent transition-colors hover:border-accent/65 hover:bg-surfaceHover/60"
      aria-expanded={expanded}
      onclick={(e) => {
        e.stopPropagation();
        onToggle?.();
      }}
      title={`Inspect inbound blast and affected tests for ${primarySeed?.qualified_name ?? primarySeedLabel}`}
      data-testid="hunk-impact-seed-btn"
    >
      {primarySeedLabel}{#if extraSeeds > 0}&nbsp;+{extraSeeds}{/if}
    </button>

    <button
      type="button"
      class="cursor-pointer rounded border border-edge bg-surface px-1.5 py-0.5 font-mono text-micro tabular-nums text-textPrimary transition-colors hover:border-accent/65"
      aria-expanded={expanded}
      onclick={(e) => {
        e.stopPropagation();
        onToggle?.();
      }}
      title={isWorkingTreeApprox
        ? `${callerCount} direct caller(s), ${item.impacted_count} total impacted (working-tree estimate)`
        : qualified
          ? `At least ${callerCount} direct caller(s), ${item.impacted_count} total impacted (lower bound)`
          : `${callerCount} direct caller(s), ${item.impacted_count} total impacted`}
      data-testid="hunk-impact-callers"
    >
      {prefix}{callerCount} {callerCount === 1 ? "caller" : "callers"}
    </button>

    <button
      type="button"
      class="cursor-pointer rounded border border-edge bg-surface px-1.5 py-0.5 font-mono text-micro tabular-nums text-textPrimary transition-colors hover:border-accent/65"
      aria-expanded={expanded}
      onclick={(e) => {
        e.stopPropagation();
        onToggle?.();
      }}
      title={isWorkingTreeApprox
        ? `${testCount} affected test file(s) (working-tree estimate)`
        : qualified
          ? `At least ${testCount} affected test file(s) (lower bound)`
          : `${testCount} affected test file(s)`}
      data-testid="hunk-impact-tests"
    >
      {prefix}{testCount} {testCount === 1 ? "test" : "tests"}
    </button>

    <span
      class="rounded border px-1.5 py-0.5 font-mono text-micro {signalTone}"
      title={`Module test coverage signal: ${item.test_signal}`}
      data-testid="hunk-impact-test-signal"
    >
      tests: {item.test_signal}
    </span>

    {#if isWorkingTreeApprox}
      <button
        type="button"
        class="cursor-pointer rounded border border-warn/65 bg-warn/10 px-1.5 py-0.5 font-mono text-micro text-warn transition-colors hover:bg-warn/20"
        aria-expanded={expanded}
        onclick={(e) => {
          e.stopPropagation();
          onToggle?.();
        }}
        title="Uncommitted working-tree line numbers are approximate matches against indexed HEAD"
        data-testid="hunk-impact-basis-badge"
      >
        working-tree estimate
      </button>
    {/if}

    {#if primaryUnattributed}
      <button
        type="button"
        class="cursor-pointer rounded border border-warn/65 bg-warn/10 px-1.5 py-0.5 font-sans text-micro text-warn transition-colors hover:bg-warn/20"
        aria-expanded={expanded}
        onclick={(e) => {
          e.stopPropagation();
          onToggle?.();
        }}
        title={primaryUnattributed.reason}
        data-testid="hunk-impact-unattributed-badge"
      >
        {unattributedBadgeLabel(primaryUnattributed.reason_kind)}
      </button>
    {/if}
  {:else if primaryUnattributed}
    <button
      type="button"
      class="cursor-pointer rounded border border-warn/65 bg-warn/10 px-1.5 py-0.5 font-sans text-micro text-warn transition-colors hover:bg-warn/20"
      aria-expanded={expanded}
      onclick={(e) => {
        e.stopPropagation();
        onToggle?.();
      }}
      title={primaryUnattributed.reason}
      data-testid="hunk-impact-unattributed-badge"
    >
      {unattributedBadgeLabel(primaryUnattributed.reason_kind)}
    </button>
    {#if isFileFallback && (item.impacted_count > 0 || testCount > 0)}
      <button
        type="button"
        class="cursor-pointer rounded border border-edge bg-surface px-1.5 py-0.5 font-mono text-micro tabular-nums text-textSecondary transition-colors hover:border-accent/65"
        aria-expanded={expanded}
        onclick={(e) => {
          e.stopPropagation();
          onToggle?.();
        }}
        title="Whole-file reach at indexed HEAD (estimate, not a hunk lower bound)"
        data-testid="hunk-impact-file-estimate"
      >
        file-level estimate · {item.impacted_count} impacted
      </button>
    {:else if item.impacted_count > 0 || testCount > 0}
      <button
        type="button"
        class="cursor-pointer rounded border border-edge bg-surface px-1.5 py-0.5 font-mono text-micro tabular-nums text-textSecondary transition-colors hover:border-accent/65"
        aria-expanded={expanded}
        onclick={(e) => {
          e.stopPropagation();
          onToggle?.();
        }}
        title="Partial reach (lower bound)"
        data-testid="hunk-impact-callers"
      >
        ≥{item.impacted_count} impacted · ≥{testCount} {testCount === 1 ? "test" : "tests"}
      </button>
    {/if}
  {:else if item.walk_incomplete || item.refusals.length > 0}
    <button
      type="button"
      class="cursor-pointer rounded border border-warn/65 bg-warn/10 px-1.5 py-0.5 font-sans text-micro text-warn transition-colors hover:bg-warn/20"
      aria-expanded={expanded}
      onclick={(e) => {
        e.stopPropagation();
        onToggle?.();
      }}
      title={item.walk_incomplete ?? item.refusals.join("; ")}
      data-testid="hunk-impact-unattributed-badge"
    >
      lower bound
    </button>
  {/if}
</span>
