<script lang="ts">
  import { interfaceStore, type TerminalDockPosition } from "../../stores/interfaceStore";
  import { SESSION_TYPES } from "../../terminal/tabs";
  import {
    TERMINAL_AGENT_SCROLLBACK_DEFAULT,
    TERMINAL_FONT_MAX,
    TERMINAL_FONT_MIN,
    TERMINAL_SCROLLBACK_DEFAULT,
    TERMINAL_SCROLLBACK_MAX,
    TERMINAL_SCROLLBACK_MIN,
  } from "../../terminal/viewControls";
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
  const uid = $props.id();

  const DOCK_POSITIONS: readonly { value: TerminalDockPosition; label: string; title: string }[] = [
    { value: "bottom", label: "Bottom", title: "Dock beneath the active workspace pane" },
    { value: "right", label: "Right", title: "Dock beside the active workspace pane" },
  ];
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
        <label for={`${uid}-launcher`} class="block text-xs font-medium text-textPrimary">Default new tab</label>
        <p class="text-micro text-textMuted">Session type started by + and {shortcutTextLabel("⌃`", $hostPlatform.os)} when empty.</p>
      </div>
      <select
        id={`${uid}-launcher`}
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
    <div class="flex items-center justify-between gap-4">
      <label for={`${uid}-font-size`} class="text-xs font-medium text-textPrimary">
        Terminal font size ({$interfaceStore.terminalFontSize}px)
      </label>
      <input
        id={`${uid}-font-size`}
        type="range"
        min={TERMINAL_FONT_MIN}
        max={TERMINAL_FONT_MAX}
        step={1}
        value={$interfaceStore.terminalFontSize}
        aria-valuetext={`${$interfaceStore.terminalFontSize}px`}
        oninput={(e) => interfaceStore.setTerminalFontSize(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
    <div class="flex items-center justify-between gap-4">
      <label for={`${uid}-shell-scrollback`} class="text-xs font-medium text-textPrimary">
        Shell scrollback ({$interfaceStore.terminalScrollback} rows)
      </label>
      <input
        id={`${uid}-shell-scrollback`}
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
      <label for={`${uid}-agent-scrollback`} class="text-xs font-medium text-textPrimary">
        Agent session scrollback ({$interfaceStore.terminalAgentScrollback} rows)
      </label>
      <input
        id={`${uid}-agent-scrollback`}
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
