<script lang="ts">
  import { formatByteProgress, type ExternalTool, type ToolInstallProgress } from "../../tools/externalTools";

  let {
    tool,
    label = null,
    progress = null,
    fallbackLine = null,
    onCancel,
    compact = false,
  }: {
    tool: ExternalTool;
    label?: string | null;
    progress?: ToolInstallProgress | null;
    fallbackLine?: string | null;
    onCancel: () => void;
    compact?: boolean;
  } = $props();

  const matchingProgress = $derived(
    progress && (!progress.tool || progress.tool === tool) ? progress : null,
  );
  const phase = $derived(matchingProgress?.phase ?? null);
  const percent = $derived(
    matchingProgress?.percent != null
      ? Math.max(0, Math.min(100, Math.round(matchingProgress.percent)))
      : null,
  );
  const byteLabel = $derived(
    formatByteProgress(matchingProgress?.bytes_downloaded, matchingProgress?.bytes_total),
  );
  const retryAttempt = $derived(matchingProgress?.retry_attempt ?? null);
  const isPrebuilt = $derived(matchingProgress?.rung === "prebuilt_release");

  const headline = $derived.by(() => {
    if (phase === "verifying") return `Verifying SHA-256 for ${tool}…`;
    if (phase === "extracting") return `Extracting ${tool} binaries…`;
    if (phase === "downloading") {
      if (retryAttempt && retryAttempt > 0) {
        return `Resuming ${tool} download (retry ${retryAttempt}/3)…`;
      }
      return isPrebuilt
        ? `Downloading ${tool} (prebuilt release) · Verifying SHA-256 next`
        : `Downloading ${tool}…`;
    }
    return label ?? `Installing ${tool}…`;
  });
</script>

<div class="space-y-2 {compact ? 'pt-1' : 'pt-2'}" data-testid="tool-install-progress">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="min-w-0 flex-1 flex flex-wrap items-center gap-1.5">
      <span class="text-meta text-textPrimary font-medium truncate">
        {headline}
      </span>
      {#if retryAttempt && retryAttempt > 0}
        <span class="gp-chip text-micro" data-tone="warn" data-kind="label">
          Resuming ({retryAttempt}/3)
        </span>
      {/if}
    </div>
    <div class="flex items-center gap-2 shrink-0">
      {#if byteLabel || percent !== null}
        <span class="font-mono text-micro text-textMuted">
          {#if byteLabel}{byteLabel}{/if}{#if byteLabel && percent !== null} · {/if}{#if percent !== null}<span class="text-accent font-medium">{percent}%</span>{/if}
        </span>
      {/if}
      <button type="button" class="gp-btn" data-size="sm" onclick={onCancel}>
        Cancel
      </button>
    </div>
  </div>

  <div
    class="w-full h-1.5 rounded-full bg-background/80 border border-edge overflow-hidden"
    role="progressbar"
    aria-label={`Installing ${tool}`}
    aria-valuemin={0}
    aria-valuemax={100}
    aria-valuenow={percent ?? undefined}
  >
    {#if percent !== null}
      <div
        class="h-full w-full bg-accent rounded-full origin-left transition-transform"
        style="transform: scaleX({percent / 100})"
      ></div>
    {:else}
      <div class="h-full w-1/3 bg-accent/80 rounded-full animate-pulse"></div>
    {/if}
  </div>

  {#if isPrebuilt && !compact}
    <p class="text-micro text-textMuted">
      Resumable HTTPS download · Automatic retry enabled · No Rust or Go compiler needed
    </p>
  {:else if matchingProgress?.line || fallbackLine}
    <p class="font-mono text-micro text-textMuted truncate">
      {matchingProgress?.line ?? fallbackLine}
    </p>
  {/if}
</div>
