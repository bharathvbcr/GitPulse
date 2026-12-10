<script module lang="ts">
  export type InspectorTabTone = "warn" | "accent" | "danger" | "neutral" | "ok" | "unknown";

  export interface InspectorDrawerTab {
    id: string;
    label: string;
    badge?: string | number | null;
    attention?: boolean;
    tone?: InspectorTabTone;
    testId?: string;
  }
</script>

<script lang="ts">
  /**
   * Shared collapsible right-hand inspector drawer for code workspaces
   * (`DiffViewer` and `ConflictEditor`).
   *
   * Overlays the right edge of the workspace body rather than compressing
   * adjacent code or preview panes, keeping `ConflictEditor`'s resolved preview
   * and `DiffViewer`'s split diff usable at 1280x800. Pressing Escape closes
   * the drawer when open.
   */
  import type { Snippet } from "svelte";
  import { X } from "@lucide/svelte";
  import { LAYERS } from "../ui/layers";

  let {
    open = $bindable(false),
    title = "Inspector",
    tabs = [],
    activeTab = $bindable(""),
    testId = "workspace-inspector-drawer",
    onClose,
    children,
  }: {
    open?: boolean;
    title?: string;
    tabs?: readonly InspectorDrawerTab[];
    activeTab?: string;
    testId?: string;
    onClose?: () => void;
    children?: Snippet<[string]>;
  } = $props();

  const resolvedTab = $derived(
    tabs.length > 0
      ? (tabs.some((t) => t.id === activeTab) ? activeTab : tabs[0].id)
      : activeTab,
  );

  function close() {
    open = false;
    onClose?.();
  }

  function onWindowKeydown(event: KeyboardEvent) {
    if (!open || event.defaultPrevented) return;
    if (event.key === "Escape") {
      event.preventDefault();
      close();
    }
  }

  function dotToneClass(tone: InspectorTabTone | undefined): string {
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

<svelte:window onkeydown={onWindowKeydown} />

{#if open}
  <aside
    class="gp-float-card absolute inset-y-0 right-0 flex w-96 max-w-[calc(100%-24px)] flex-col bg-surface shadow-lg font-sans"
    style="z-index: {LAYERS.MENU}"
    aria-label={title}
    data-testid={testId}
  >
    <div class="flex shrink-0 items-center justify-between gap-2 bg-surfaceHover/30 px-3 py-2">
      {#if tabs.length > 0}
        <div
          class="gp-segmented min-w-0 flex-1 overflow-x-auto p-0.5!"
          role="tablist"
          aria-label={title}
        >
          {#each tabs as tab (tab.id)}
            {@const isActive = resolvedTab === tab.id}
            <button
              type="button"
              role="tab"
              class="gp-seg-btn flex shrink-0 items-center gap-1 px-2! text-micro"
              aria-selected={isActive ? "true" : "false"}
              data-active={isActive ? "true" : "false"}
              data-testid={tab.testId ?? `inspector-tab-${tab.id}`}
              onclick={() => (activeTab = tab.id)}
            >
              {#if tab.attention}
                <span
                  class="size-1.5 shrink-0 rounded-full {dotToneClass(tab.tone)}"
                  aria-hidden="true"
                ></span>
              {/if}
              <span>{tab.label}</span>
              {#if tab.badge !== undefined && tab.badge !== null && tab.badge !== ""}
                <span class="font-mono text-micro tabular-nums opacity-75">{tab.badge}</span>
              {/if}
            </button>
          {/each}
        </div>
      {:else}
        <h3 class="m-0 min-w-0 truncate text-xs font-semibold text-textPrimary">
          {title}
        </h3>
      {/if}

      <button
        type="button"
        class="gp-icon-btn shrink-0"
        data-size="sm"
        aria-label="Close inspector"
        title="Close inspector (Esc)"
        data-testid="inspector-close-btn"
        onclick={close}
      >
        <X size={13} />
      </button>
    </div>

    <div class="min-h-0 flex-1 overflow-y-auto p-3" data-testid="inspector-body">
      {#if children}
        {@render children(resolvedTab)}
      {/if}
    </div>
  </aside>
{/if}
