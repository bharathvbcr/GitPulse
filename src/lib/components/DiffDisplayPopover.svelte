<script lang="ts">
  import { SlidersHorizontal } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import type { DiffLayout } from "../ui/codeDisplay";
  import { LAYERS } from "../ui/layers";
  import { portal } from "../dom/portal";
  import { popover, popoverExit, restoreFocusTo } from "../ui/popover";
  import SettingSegment from "./SettingSegment.svelte";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    open = $bindable(false),
    onLayoutChange,
    onWrapChange,
    onSyntaxChange,
    onWhitespaceChange,
  }: {
    open?: boolean;
    onLayoutChange?: (layout: DiffLayout) => void;
    onWrapChange?: (next: boolean) => void;
    onSyntaxChange?: (next: boolean) => void;
    onWhitespaceChange?: (next: boolean) => void;
  } = $props();

  let triggerEl = $state<HTMLButtonElement | null>(null);

  const DIFF_LAYOUT_OPTIONS: readonly {
    value: DiffLayout;
    label: string;
    title: string;
  }[] = [
    { value: "unified", label: "Unified", title: "One column of +/- rows" },
    { value: "split", label: "Split", title: "Old beside new" },
  ];

  const popoverOptions = $derived({
    anchor: { kind: "element" as const, element: triggerEl, gap: 6, align: "end" as const },
    dismiss: {
      inside: "[data-diff-display-popover], [data-diff-display-trigger]",
      pointer: "pointerdown" as const,
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture" as const,
    },
    onDismiss: (reason: string) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });
</script>

<button
  bind:this={triggerEl}
  type="button"
  class="gp-btn shrink-0 {open ? 'border-accent text-accent' : 'text-textMuted'}"
  data-size="sm"
  data-diff-display-trigger
  data-testid="diff-display-trigger"
  aria-haspopup="dialog"
  aria-expanded={open}
  aria-label="Diff display defaults"
  title="Diff display defaults"
  onclick={() => (open = !open)}
>
  <SlidersHorizontal size={13} aria-hidden="true" />
  <span class="hidden md:inline">Display</span>
</button>

{#if open}
  <div
    use:portal={"body"}
    use:popover={popoverOptions}
    out:popoverExit
    data-diff-display-popover
    data-testid="diff-display-popover"
    role="dialog"
    aria-label="Diff display options"
    class="fixed gp-menu gp-pop w-72 shadow-float text-xs p-3 flex flex-col gap-3 select-none"
    style="z-index: {LAYERS.MENU}"
  >
    <div class="flex flex-col gap-1.5" data-popover-setting="diff-layout">
      <span class="gp-label">Default layout</span>
      <SettingSegment
        ariaLabel="Default diff layout"
        options={DIFF_LAYOUT_OPTIONS}
        value={$interfaceStore.diffLayout}
        onselect={(layout) => {
          interfaceStore.setDiffLayout(layout);
          onLayoutChange?.(layout);
        }}
      />
    </div>

    <div class="flex flex-col gap-1">
      <div data-popover-setting="diff-wrap">
        <SettingToggle
          label="Wrap long lines"
          description="Reflow lines instead of horizontal scrolling."
          ariaLabel="Open diffs with word wrap on"
          checked={$interfaceStore.diffWordWrap}
          onchange={(next) => {
            interfaceStore.setDiffWordWrap(next);
            onWrapChange?.(next);
          }}
        />
      </div>
      <div data-popover-setting="diff-syntax">
        <SettingToggle
          label="Syntax highlighting"
          description="Language coloring inside diff rows."
          ariaLabel="Open diffs with syntax highlighting on"
          checked={$interfaceStore.diffSyntaxHighlight}
          onchange={(next) => {
            interfaceStore.setDiffSyntaxHighlight(next);
            onSyntaxChange?.(next);
          }}
        />
      </div>
      <div data-popover-setting="diff-whitespace">
        <SettingToggle
          label="Ignore whitespace"
          description="Hide whitespace-only changes."
          ariaLabel="Open repositories with whitespace-only changes ignored"
          checked={$interfaceStore.diffIgnoreWhitespace}
          onchange={(next) => {
            interfaceStore.setDiffIgnoreWhitespace(next);
            onWhitespaceChange?.(next);
          }}
        />
      </div>
    </div>
  </div>
{/if}
