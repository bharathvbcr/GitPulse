<script module lang="ts">
  export type HeaderPillTone = "warn" | "accent" | "danger" | "neutral" | "ok" | "unknown";

  export interface HeaderStatusPill {
    id: string;
    label: string;
    /** Optional short count or status badge shown inside the pill. */
    badge?: string | number | null;
    /** Semantic tone matching design tokens. */
    tone?: HeaderPillTone;
    /** Renders a compact attention dot to keep degraded states visible when the drawer is closed. */
    attention?: boolean;
    /** Marks the pill as pressed/active while its drawer panel is open. */
    active?: boolean;
    title?: string;
    testId?: string;
    onclick?: () => void;
  }
</script>

<script lang="ts">
  /**
   * Shared compact top header bar for code-centric workspaces (`DiffViewer` and
   * `ConflictEditor`).
   *
   * Caps top-level chrome to at most two compact rows (identity + optional
   * subbar) so code and conflict blocks always own the vertical viewport.
   * Secondary diagnostics and tools stay behind status pills that toggle
   * `WorkspaceInspectorDrawer`, keeping degraded cues visible while closed.
   */
  import type { Snippet } from "svelte";

  let {
    title = "",
    subtitle = "",
    titleTooltip,
    onTitleClick,
    statusPills = [],
    testId = "code-workspace-header",
    icon,
    identity,
    meta,
    actions,
    subbar,
  }: {
    title?: string;
    subtitle?: string;
    titleTooltip?: string;
    onTitleClick?: () => void;
    statusPills?: readonly HeaderStatusPill[];
    testId?: string;
    icon?: Snippet;
    identity?: Snippet;
    meta?: Snippet;
    actions?: Snippet;
    subbar?: Snippet;
  } = $props();

  function pillToneClass(tone: HeaderPillTone | undefined, active: boolean | undefined): string {
    if (active) {
      switch (tone) {
        case "warn":
          return "border-warn bg-warn/15 text-warn";
        case "danger":
          return "border-danger bg-danger/15 text-danger";
        case "unknown":
          return "border-unknown bg-unknown/15 text-unknown";
        case "ok":
          return "border-ok bg-ok/15 text-ok";
        default:
          return "border-accent bg-accent/15 text-accent";
      }
    }
    switch (tone) {
      case "warn":
        return "border-warn bg-warn/10 text-warn hover:bg-warn/15";
      case "danger":
        return "border-danger bg-danger/10 text-danger hover:bg-danger/15";
      case "unknown":
        return "border-unknown bg-unknown/10 text-unknown hover:bg-unknown/15";
      case "ok":
        return "border-ok bg-ok/10 text-ok hover:bg-ok/15";
      case "accent":
        return "border-accent bg-accent/10 text-accent hover:bg-accent/15";
      default:
        return "border-edge bg-surfaceHover/50 text-textMuted hover:bg-surfaceHover hover:text-textPrimary";
    }
  }

  function dotToneClass(tone: HeaderPillTone | undefined): string {
    switch (tone) {
      case "warn":
        return "bg-warn";
      case "danger":
        return "bg-danger";
      case "unknown":
        return "bg-unknown";
      case "ok":
        return "bg-ok";
      case "accent":
        return "bg-accent";
      default:
        return "bg-textMuted";
    }
  }
</script>

<header
  class="flex shrink-0 select-none flex-col bg-surface/40 font-sans"
  data-testid={testId}
>
  <div class="flex min-h-9 flex-wrap items-center gap-x-2 gap-y-1 px-3 py-1">
    {#if icon}
      <span class="flex shrink-0 items-center">{@render icon()}</span>
    {/if}

    {#if identity}
      {@render identity()}
    {:else if title}
      {#if onTitleClick}
        <button
          type="button"
          class="min-w-0 truncate text-left text-xs font-medium text-textPrimary hover:text-accent"
          title={titleTooltip ?? title}
          onclick={onTitleClick}
        >
          {title}
        </button>
      {:else}
        <h2
          class="m-0 shrink-0 text-xs font-semibold text-textPrimary"
          title={titleTooltip ?? title}
        >
          {title}
        </h2>
      {/if}
      {#if subtitle}
        <span
          class="min-w-0 truncate font-mono text-meta text-textMuted"
          title={subtitle}
        >
          {subtitle}
        </span>
      {/if}
    {/if}

    {#if meta}
      {@render meta()}
    {/if}

    {#if statusPills.length > 0}
      <div class="flex shrink-0 items-center gap-1.5" data-testid="workspace-status-pills">
        {#each statusPills as pill (pill.id)}
          <button
            type="button"
            class="inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-micro font-medium transition-colors {pillToneClass(pill.tone, pill.active)}"
            aria-pressed={pill.active ? "true" : "false"}
            title={pill.title ?? pill.label}
            data-testid={pill.testId ?? `header-pill-${pill.id}`}
            data-tone={pill.tone ?? "neutral"}
            onclick={pill.onclick}
          >
            {#if pill.attention}
              <span
                class="size-1.5 shrink-0 rounded-full {dotToneClass(pill.tone)}"
                aria-hidden="true"
                data-attention-dot
              ></span>
            {/if}
            <span class="truncate">{pill.label}</span>
            {#if pill.badge !== undefined && pill.badge !== null && pill.badge !== ""}
              <span class="rounded-full bg-background/60 px-1 font-mono text-micro tabular-nums">
                {pill.badge}
              </span>
            {/if}
          </button>
        {/each}
      </div>
    {/if}

    {#if actions}
      <div class="ml-auto flex shrink-0 items-center gap-1.5">
        {@render actions()}
      </div>
    {/if}
  </div>

  {#if subbar}
    <div
      class="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1 bg-background/40 px-3 py-1"
      data-testid="workspace-header-subbar"
    >
      {@render subbar()}
    </div>
  {/if}
</header>

<style>
  header {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 0;
    padding: 0;
  }
</style>
