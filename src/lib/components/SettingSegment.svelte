<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" generics="T extends string | number">
  /**
   * One owner for the settings segmented control. Five preferences now use
   * this shape; hand-writing each one is how `aria-pressed` and `data-active`
   * drift apart, which leaves a control that looks selected but announces
   * nothing.
   */
  let {
    ariaLabel,
    options,
    value,
    onselect,
    size = "default",
    disabled = false,
  }: {
    /** Group name for screen readers, e.g. "Theme appearance". */
    ariaLabel: string;
    options: readonly { value: T; label: string; title?: string; disabled?: boolean }[];
    value: T;
    onselect?: (next: T) => void;
    /** "sm" sets the labels in metadata type for a control inside a field or a narrow rail. */
    size?: "default" | "sm";
    disabled?: boolean;
  } = $props();
</script>

<div class="gp-segmented" role="group" aria-label={ariaLabel} data-size={size === "sm" ? "sm" : undefined}>
  {#each options as option (option.value)}
    <button
      type="button"
      onclick={() => {
        if (!disabled && !option.disabled) onselect?.(option.value);
      }}
      disabled={disabled || option.disabled === true}
      aria-pressed={value === option.value}
      data-active={value === option.value ? "true" : "false"}
      class="gp-seg-btn"
      title={option.title ?? option.label}
    >
      {option.label}
    </button>
  {/each}
</div>
