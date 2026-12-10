<script lang="ts">
  import { interfaceStore, type TerminalDockPosition } from "../../stores/interfaceStore";
  import { SESSION_TYPES } from "../../terminal/tabs";
  import {
    TERMINAL_AGENT_SCROLLBACK_DEFAULT,
    TERMINAL_FONT_MAX,
    TERMINAL_FONT_MIN,
    TERMINAL_LINE_HEIGHT_MAX,
    TERMINAL_LINE_HEIGHT_MIN,
    TERMINAL_MIN_CONTRAST_MAX,
    TERMINAL_MIN_CONTRAST_MIN,
    TERMINAL_SCROLLBACK_DEFAULT,
    TERMINAL_SCROLLBACK_MAX,
    TERMINAL_SCROLLBACK_MIN,
    type TerminalCursorStyle,
  } from "../../terminal/viewControls";
  import { normalizeFamily } from "../../ui/appearance/fonts";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import Checkbox from "../Checkbox.svelte";
  import SettingSegment from "../SettingSegment.svelte";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row, so a
   * search lands on the card it matched and each card gets its own pill; the
   * three share one lazily loaded chunk.
   */
  let { part }: { part: "dock" | "type" | "input" } = $props();

  const DOCK_POSITIONS: readonly { value: TerminalDockPosition; label: string; title: string }[] = [
    { value: "bottom", label: "Bottom", title: "Dock beneath the active workspace pane" },
    { value: "right", label: "Right", title: "Dock beside the active workspace pane" },
  ];

  const CURSOR_STYLES: readonly { value: TerminalCursorStyle; label: string; title: string }[] = [
    { value: "block", label: "Block", title: "Solid block cursor" },
    { value: "underline", label: "Underline", title: "Horizontal underline cursor" },
    { value: "bar", label: "Bar", title: "Vertical I-beam cursor" },
  ];

  let fontFamilyDraft = $state("");
  let fontFamilyInvalid = $state(false);
  $effect(() => {
    fontFamilyDraft = $interfaceStore.terminalFontFamily;
    fontFamilyInvalid = false;
  });

  function commitTerminalFontFamily(text: string) {
    const family = normalizeFamily(text);
    if (family === null) {
      fontFamilyInvalid = true;
      return;
    }
    fontFamilyInvalid = false;
    interfaceStore.setTerminalFontFamily(family);
  }
</script>

{#if part === "dock"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Dock &amp; Default Launcher</h3>
    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">Dock placement</div>
        <p class="text-micro text-textMuted">Where the docked terminal sits relative to the repository view.</p>
      </div>
      <SettingSegment
        options={DOCK_POSITIONS}
        value={$interfaceStore.terminalDockPosition}
        ariaLabel="Terminal dock placement"
        onselect={(pos) => interfaceStore.setTerminalDockPosition(pos)}
      />
    </div>
    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">Default new tab</div>
        <p class="text-micro text-textMuted">Session type started by + and {shortcutTextLabel("⌃`", $hostPlatform.os)} when empty.</p>
      </div>
      <select
        class="gp-select text-xs"
        value={$interfaceStore.terminalLauncher}
        onchange={(e) => interfaceStore.setTerminalLauncher((e.currentTarget as HTMLSelectElement).value as any)}
      >
        {#each SESSION_TYPES as st (st.kind)}
          <option value={st.kind}>{st.label}</option>
        {/each}
      </select>
    </div>
  </section>
{:else if part === "type"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Typography &amp; Buffer</h3>
    <div class="flex flex-col gap-1">
      <div class="flex items-center justify-between gap-4">
        <div>
          <div class="text-xs font-medium text-textPrimary">Terminal font family</div>
          <p class="text-micro text-textMuted">Leave blank to inherit the code font.</p>
        </div>
        <input
          type="text"
          class="gp-field text-xs w-48"
          data-size="sm"
          bind:value={fontFamilyDraft}
          placeholder="Inherit code font"
          maxlength="64"
          spellcheck="false"
          autocomplete="off"
          aria-label="Terminal font family"
          aria-invalid={fontFamilyInvalid}
          data-invalid={fontFamilyInvalid ? "" : undefined}
          onchange={(e) => commitTerminalFontFamily((e.currentTarget as HTMLInputElement).value)}
        />
      </div>
      {#if fontFamilyInvalid}
        <p class="text-micro text-danger" role="alert">
          Use one font family name: letters, digits, spaces and hyphens.
        </p>
      {/if}
    </div>
    <div class="flex items-center justify-between gap-4">
      <div class="text-xs font-medium text-textPrimary">
        Terminal font size ({$interfaceStore.terminalFontSize}px)
      </div>
      <input
        type="range"
        min={TERMINAL_FONT_MIN}
        max={TERMINAL_FONT_MAX}
        step={1}
        value={$interfaceStore.terminalFontSize}
        oninput={(e) => interfaceStore.setTerminalFontSize(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
    <div class="flex items-center justify-between gap-4">
      <div class="text-xs font-medium text-textPrimary">
        Line height ({$interfaceStore.terminalLineHeight.toFixed(2)}×)
      </div>
      <input
        type="range"
        aria-label="Terminal line height"
        min={TERMINAL_LINE_HEIGHT_MIN}
        max={TERMINAL_LINE_HEIGHT_MAX}
        step={0.05}
        value={$interfaceStore.terminalLineHeight}
        oninput={(e) => interfaceStore.setTerminalLineHeight(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">
          Minimum contrast ({$interfaceStore.terminalMinimumContrastRatio === 1
            ? "Off"
            : `${$interfaceStore.terminalMinimumContrastRatio}:1`})
        </div>
        <p class="text-micro text-textMuted">Raises low-contrast terminal text against its cell background (4.5:1 for WCAG AA).</p>
      </div>
      <input
        type="range"
        aria-label="Terminal minimum contrast ratio"
        min={TERMINAL_MIN_CONTRAST_MIN}
        max={TERMINAL_MIN_CONTRAST_MAX}
        step={0.5}
        value={$interfaceStore.terminalMinimumContrastRatio}
        oninput={(e) => interfaceStore.setTerminalMinimumContrastRatio(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
    <div class="flex items-center justify-between gap-4">
      <div class="text-xs font-medium text-textPrimary">
        Shell scrollback ({$interfaceStore.terminalScrollback} rows)
      </div>
      <input
        type="number"
        class="gp-field text-xs w-28"
        data-size="sm"
        min={TERMINAL_SCROLLBACK_MIN}
        max={TERMINAL_SCROLLBACK_MAX}
        placeholder={String(TERMINAL_SCROLLBACK_DEFAULT)}
        value={$interfaceStore.terminalScrollback}
        onchange={(e) => interfaceStore.setTerminalScrollback(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
    <div class="flex items-center justify-between gap-4">
      <div class="text-xs font-medium text-textPrimary">
        Agent session scrollback ({$interfaceStore.terminalAgentScrollback} rows)
      </div>
      <input
        type="number"
        class="gp-field text-xs w-28"
        data-size="sm"
        min={TERMINAL_SCROLLBACK_MIN}
        max={TERMINAL_SCROLLBACK_MAX}
        placeholder={String(TERMINAL_AGENT_SCROLLBACK_DEFAULT)}
        value={$interfaceStore.terminalAgentScrollback}
        onchange={(e) => interfaceStore.setTerminalAgentScrollback(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-2">
    <h3 class="gp-label">Input &amp; Rendering</h3>
    <div class="flex items-center justify-between gap-4 pb-1">
      <div>
        <div class="text-xs font-medium text-textPrimary">Cursor style</div>
        <p class="text-micro text-textMuted">Shape of the active terminal cursor.</p>
      </div>
      <SettingSegment
        options={CURSOR_STYLES}
        value={$interfaceStore.terminalCursorStyle}
        ariaLabel="Terminal cursor style"
        onselect={(style) => interfaceStore.setTerminalCursorStyle(style)}
      />
    </div>
    <Checkbox
      label="Blinking cursor"
      checked={$interfaceStore.terminalCursorBlink}
      onchange={(next) => interfaceStore.setTerminalCursorBlink(next)}
    />
    <Checkbox
      label="Copy selected text automatically"
      checked={$interfaceStore.terminalCopyOnSelect}
      onchange={(next) => interfaceStore.setTerminalCopyOnSelect(next)}
    />
    <Checkbox
      label="Prompt box under agent terminals (for dictation and proofreading)"
      checked={$interfaceStore.terminalAgentComposer}
      onchange={(next) => interfaceStore.setTerminalAgentComposer(next)}
    />
    <Checkbox
      label={`Treat ${$hostPlatform.os === "macos" ? "Option" : "Alt"} as Meta`}
      checked={$interfaceStore.terminalOptionAsMeta}
      onchange={(next) => interfaceStore.setTerminalOptionAsMeta(next)}
    />
    <Checkbox
      label="Smooth wheel scrolling"
      checked={$interfaceStore.terminalSmoothWheel}
      onchange={(next) => interfaceStore.setTerminalSmoothWheel(next)}
    />
    <Checkbox
      label="Hardware-accelerated WebGL terminal renderer"
      checked={$interfaceStore.terminalGpu}
      onchange={(next) => interfaceStore.setTerminalGpu(next)}
    />
    <Checkbox
      label="Screen-reader accessibility tree (VoiceOver)"
      checked={$interfaceStore.terminalScreenReader}
      onchange={(next) => interfaceStore.setTerminalScreenReader(next)}
    />
  </section>
{/if}
