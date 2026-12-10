<script lang="ts">
  import { TriangleAlert, LoaderCircle, RefreshCw, Wrench, X } from "@lucide/svelte";
  import { buildDevmap, refreshDevmap } from "../codeintel/client";
  import {
    buildFailureReason,
    type DevmapBuildOutcome,
  } from "../codeintel/types";
  import type {
    ResolvedSymbolPeek,
    SymbolPeekResult,
  } from "../codeintel/inlineNavigation";
  import {
    detectLanguageFromPath,
    tokenClass,
    tokenizeLine,
  } from "../files/syntaxHighlight";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import {
    popover,
    popoverExit,
    type PopoverAnchor,
    type PopoverOptions,
  } from "../ui/popover";

  interface Props {
    open: boolean;
    repoPath: string;
    symbolName: string;
    anchor: PopoverAnchor | null;
    loading?: boolean;
    result: SymbolPeekResult | null;
    onClose: () => void;
    onOpenInCode: (resolved: ResolvedSymbolPeek) => void;
    onRetry?: () => void | Promise<void>;
  }

  let {
    open,
    repoPath,
    symbolName,
    anchor,
    loading = false,
    result,
    onClose,
    onOpenInCode,
    onRetry,
  }: Props = $props();

  let actionBusy = $state<"build" | "refresh" | null>(null);
  let actionError = $state<string | null>(null);

  // Reset transient action state when a new lookup opens or finishes.
  $effect(() => {
    void symbolName;
    void result;
    actionError = null;
  });

  // Close the popover if the active repository changes underneath it.
  let openedRepoPath: string | null = null;
  $effect(() => {
    if (!open) {
      openedRepoPath = null;
      return;
    }
    if (openedRepoPath === null) {
      openedRepoPath = repoPath;
      return;
    }
    if (openedRepoPath !== repoPath) {
      openedRepoPath = repoPath;
      onClose();
    }
  });

  function formatKindBadge(kind: string): string {
    const normalized = kind.trim().toLowerCase();
    switch (normalized) {
      case "function":
      case "fn":
      case "method":
        return "fn";
      case "interface":
        return "iface";
      case "constant":
        return "const";
      case "variable":
        return "var";
      case "module":
        return "mod";
      default:
        return normalized ? normalized.slice(0, 8) : "sym";
    }
  }

  const resolved = $derived(result?.status === "resolved" ? result : null);

  const locationLabel = $derived.by(() => {
    if (!resolved) return "";
    return resolved.endLine > resolved.line
      ? `${resolved.filePath}:${resolved.line}-${resolved.endLine}`
      : `${resolved.filePath}:${resolved.line}`;
  });

  const isStale = $derived(
    result !== null &&
      result.status !== "unavailable" &&
      result.sourceFreshness.fresh === false,
  );

  const staleMessage = $derived.by(() => {
    if (!isStale || !result) return "";
    const reason = result.sourceFreshness.reason?.trim();
    return reason || "DevMap index is behind working tree";
  });

  const snippetLanguage = $derived(
    resolved ? detectLanguageFromPath(resolved.filePath) : "plaintext",
  );

  const snippetLines = $derived.by(() => {
    if (!resolved || !resolved.sourceSpan) return [] as string[];
    const trimmed = resolved.sourceSpan.replace(/\r\n/g, "\n").replace(/\n+$/, "");
    return trimmed ? trimmed.split("\n") : [];
  });

  const emptySnippetReason = $derived.by(() => {
    if (!resolved || snippetLines.length > 0) return null;
    if (resolved.sourceUnavailableReason?.trim()) {
      return resolved.sourceUnavailableReason.trim();
    }
    if (resolved.sourceSpanOmittedBytes > 0) {
      return `Source snippet was omitted by the query budget (${resolved.sourceSpanOmittedBytes} bytes).`;
    }
    return "Definition body is unavailable in the DevMap index.";
  });

  const popoverOptions = $derived<PopoverOptions>({
    anchor: anchor ?? undefined,
    estimate: { width: 700, height: 320 },
    inset: 12,
    dismiss: {
      pointer: "pointerdown",
      contextmenu: true,
      escape: "capture",
      scroll: false,
      resize: true,
    },
    onDismiss: () => onClose(),
    revision: `${loading}:${result?.status ?? "none"}:${actionBusy ?? ""}:${actionError ?? ""}`,
  });

  async function runDevmapAction(kind: "build" | "refresh"): Promise<void> {
    if (!repoPath || actionBusy) return;
    actionBusy = kind;
    actionError = null;
    try {
      const outcome: DevmapBuildOutcome =
        kind === "build"
          ? await buildDevmap(repoPath)
          : await refreshDevmap(repoPath);
      if (!outcome.ok) {
        actionError = buildFailureReason(
          outcome,
          kind === "build" ? "DevMap build failed." : "DevMap refresh failed.",
        );
        return;
      }
      await onRetry?.();
    } catch (err) {
      actionError =
        err instanceof Error && err.message.trim()
          ? err.message.trim()
          : kind === "build"
            ? "DevMap build failed."
            : "DevMap refresh failed.";
    } finally {
      actionBusy = null;
    }
  }
</script>

{#if open}
  <div
    use:portal={"body"}
    use:popover={popoverOptions}
    out:popoverExit
    class="fixed w-[min(700px,calc(100vw-24px))] overflow-hidden rounded-lg border border-edgeStrong bg-surface text-xs text-textPrimary shadow-float"
    style="z-index: {LAYERS.MENU}"
    role="dialog"
    aria-label={`Definition peek for ${symbolName}`}
    data-testid="symbol-peek-popover"
  >
    <!-- Header -->
    <div class="flex items-center justify-between gap-2 bg-surfaceHover/60 px-3 py-1.5">
      <div class="flex min-w-0 items-center gap-2">
        {#if resolved}
          <span
            class="gp-chip shrink-0 font-mono"
            data-tone="accent"
            data-testid="symbol-peek-kind"
          >
            {formatKindBadge(resolved.kind)}
          </span>
        {/if}
        <span
          class="shrink-0 font-mono font-semibold text-textPrimary"
          data-testid="symbol-peek-name"
        >
          {resolved?.symbolName ?? symbolName}
        </span>
        {#if locationLabel}
          <span
            class="truncate font-mono text-meta text-textMuted"
            title={locationLabel}
            data-testid="symbol-peek-location"
          >
            {locationLabel}
          </span>
        {/if}
      </div>

      <div class="flex shrink-0 items-center gap-1.5">
        {#if resolved}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="symbol-peek-open-in-code"
            onclick={() => onOpenInCode(resolved)}
          >
            Open in Code
          </button>
        {/if}
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          aria-label="Close definition peek"
          data-testid="symbol-peek-close"
          onclick={onClose}
        >
          <X size={14} />
        </button>
      </div>
    </div>

    <!-- Stale-index warning strip -->
    {#if !loading && isStale}
      <div
        class="flex items-center justify-between gap-2 bg-warn/15 px-3 py-1.5 text-warn"
        data-testid="symbol-peek-stale-banner"
      >
        <div class="flex min-w-0 items-center gap-2">
          <TriangleAlert size={13} class="shrink-0 text-warn" aria-hidden="true" />
          <span class="truncate text-meta font-medium text-warn">{staleMessage}</span>
        </div>
        <button
          type="button"
          class="gp-btn shrink-0 border-warn/35 text-warn"
          data-size="sm"
          disabled={actionBusy !== null}
          data-testid="symbol-peek-refresh-devmap"
          onclick={() => void runDevmapAction("refresh")}
        >
          {#if actionBusy === "refresh"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            <span>Refreshing…</span>
          {:else}
            <RefreshCw size={12} aria-hidden="true" />
            <span>Refresh DevMap</span>
          {/if}
        </button>
      </div>
    {/if}

    <!-- Body -->
    {#if loading}
      <div
        class="flex items-center gap-2 bg-background px-3 py-4 text-meta text-textMuted"
        data-testid="symbol-peek-loading"
      >
        <LoaderCircle size={13} class="animate-spin text-accent" aria-hidden="true" />
        <span>Resolving <span class="font-mono text-textPrimary">{symbolName}</span>…</span>
      </div>
    {:else if resolved}
      {#if snippetLines.length > 0}
        <div
          class="max-h-80 overflow-auto bg-background py-1.5 font-mono text-xs"
          data-testid="symbol-peek-snippet"
        >
          {#each snippetLines as codeLine, idx (idx)}
            <div class="flex items-stretch leading-5">
              <span class="w-10 shrink-0 select-none pr-2 text-right text-faint">
                {resolved.line + idx}
              </span>
              <pre class="flex-1 whitespace-pre px-2 text-textPrimary">{#each tokenizeLine(codeLine, snippetLanguage) as tok}<span class={tokenClass(tok.type)}>{tok.text}</span>{/each}</pre>
            </div>
          {/each}
          {#if resolved.sourceSpanOmittedBytes > 0}
            <div class="px-3 pt-1.5 font-sans text-micro text-textMuted">
              Snippet truncated ({resolved.sourceSpanOmittedBytes} bytes omitted). Open in Code for the full definition.
            </div>
          {/if}
        </div>
      {:else}
        <div
          class="bg-background px-3 py-3 text-meta text-textMuted"
          data-testid="symbol-peek-empty-span"
        >
          <p>{emptySnippetReason}</p>
        </div>
      {/if}
    {:else if result?.status === "unavailable"}
      <div
        class="flex flex-col gap-2 bg-background px-3 py-3"
        data-testid="symbol-peek-unavailable"
      >
        <div class="flex items-start gap-2 text-meta text-textPrimary">
          <TriangleAlert size={14} class="mt-0.5 shrink-0 text-warn" aria-hidden="true" />
          <p class="min-w-0 break-words" data-testid="symbol-peek-unavailable-reason">
            {result.reason}
          </p>
        </div>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={actionBusy !== null}
            data-testid="symbol-peek-build-devmap"
            onclick={() => void runDevmapAction("build")}
          >
            {#if actionBusy === "build"}
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
              <span>Building DevMap…</span>
            {:else}
              <Wrench size={12} aria-hidden="true" />
              <span>Build DevMap</span>
            {/if}
          </button>
        </div>
      </div>
    {:else if result?.status === "not_found"}
      <div
        class="bg-background px-3 py-3 text-meta text-textMuted"
        data-testid="symbol-peek-not-found"
      >
        No DevMap definition found for <span class="font-mono text-textPrimary">{symbolName}</span>.
      </div>
    {/if}

    {#if actionError}
      <div class="gp-separator" aria-hidden="true"></div>
      <div
        class="bg-danger/10 px-3 py-1.5 text-meta text-danger"
        role="alert"
        data-testid="symbol-peek-action-error"
      >
        {actionError}
      </div>
    {/if}
  </div>
{/if}
