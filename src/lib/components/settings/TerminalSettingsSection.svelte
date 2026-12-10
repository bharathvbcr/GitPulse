<script lang="ts">
  import { interfaceStore, type TerminalDockPosition } from "../../stores/interfaceStore";
  import { SESSION_TYPES } from "../../terminal/tabs";
  import {
    TERMINAL_FONT_MAX,
    TERMINAL_FONT_MIN,
  } from "../../terminal/viewControls";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import SettingSegment from "../SettingSegment.svelte";
  import SettingToggle from "../SettingToggle.svelte";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row, so a
   * search lands on the card it matched; the three share one lazily loaded chunk.
   */
  let { part }: { part: "dock" | "type" | "input" } = $props();

  const DOCK_POSITIONS: readonly { value: TerminalDockPosition; label: string; title: string }[] = [
    { value: "bottom", label: "Bottom", title: "Dock beneath the active workspace pane" },
    { value: "right", label: "Right", title: "Dock beside the active workspace pane" },
  ];

  const TERMINAL_SCROLLBACK_OPTIONS: readonly { value: string; label: string; title: string }[] =
    [500, 1000, 2000, 4000, 5000, 10000, 20000].map((rows) => ({
      value: String(rows),
      label: rows.toLocaleString("en-US"),
      title: `Keep ${rows.toLocaleString("en-US")} rows of history`,
    }));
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
        aria-label="Default new terminal tab"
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
    <h3 class="gp-label">Typography &amp; Scrollback</h3>
    <div class="flex items-center justify-between gap-4">
      <div class="text-xs font-medium text-textPrimary">
        Terminal font size ({$interfaceStore.terminalFontSize}px)
      </div>
      <input
        type="range"
        aria-label="Terminal font size"
        min={TERMINAL_FONT_MIN}
        max={TERMINAL_FONT_MAX}
        step={1}
        value={$interfaceStore.terminalFontSize}
        oninput={(e) => interfaceStore.setTerminalFontSize(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>
    <div class="flex flex-col gap-1.5">
      <div class="text-meta text-textMuted">Shell scrollback (rows)</div>
      <SettingSegment
        ariaLabel="Shell terminal scrollback rows"
        options={TERMINAL_SCROLLBACK_OPTIONS}
        value={String($interfaceStore.terminalScrollback)}
        onselect={(rows) => interfaceStore.setTerminalScrollback(Number(rows))}
      />
    </div>
    <div class="flex flex-col gap-1.5">
      <div class="text-meta text-textMuted">Agent and task run scrollback (rows)</div>
      <SettingSegment
        ariaLabel="Agent terminal scrollback rows"
        options={TERMINAL_SCROLLBACK_OPTIONS}
        value={String($interfaceStore.terminalAgentScrollback)}
        onselect={(rows) => interfaceStore.setTerminalAgentScrollback(Number(rows))}
      />
      <p class="text-micro text-textMuted">
        Rows of history each terminal keeps. Lowering a value trims open terminals at once.
      </p>
    </div>
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-1">
    <h3 class="gp-label mb-1">Input &amp; Rendering</h3>
    <SettingToggle
      label="Select to copy in terminals"
      description="Selecting text in a terminal copies it to your clipboard on mouse release, stripping trailing padding. Applies to open terminals at once."
      ariaLabel="Select to copy in terminals"
      checked={$interfaceStore.terminalCopyOnSelect}
      onchange={(next) => interfaceStore.setTerminalCopyOnSelect(next)}
    />
    <SettingToggle
      label="Prompt box under agent terminals"
      description="Adds a text field under Claude, Codex and other agent sessions for dictation, proofreading, and writing tools."
      ariaLabel="Prompt box under agent terminals"
      checked={$interfaceStore.terminalAgentComposer}
      onchange={(next) => interfaceStore.setTerminalAgentComposer(next)}
    />
    <SettingToggle
      label={`Treat ${$hostPlatform.os === "macos" ? "Option" : "Alt"} as Meta`}
      description="Moves by word and reaches shell and agent shortcuts instead of typing accented symbols. Applies to open terminals at once."
      ariaLabel={`Treat ${$hostPlatform.os === "macos" ? "Option" : "Alt"} as Meta in terminals`}
      checked={$interfaceStore.terminalOptionAsMeta}
      onchange={(next) => interfaceStore.setTerminalOptionAsMeta(next)}
    />
    <SettingToggle
      label="Smooth mouse-wheel scrolling"
      description="A mouse-wheel notch glides over a moment instead of jumping several rows. Trackpads always scroll directly."
      ariaLabel="Smooth mouse-wheel scrolling in terminals"
      checked={$interfaceStore.terminalSmoothWheel}
      onchange={(next) => interfaceStore.setTerminalSmoothWheel(next)}
    />
    <SettingToggle
      label="GPU terminal rendering"
      description="Draws visible terminals with WebGL instead of page elements, keeping rapidly redrawing agents off the UI main thread."
      ariaLabel="GPU terminal rendering"
      checked={$interfaceStore.terminalGpu}
      onchange={(next) => interfaceStore.setTerminalGpu(next)}
    />
    <SettingToggle
      label="Terminal screen reader support"
      description="Builds an accessible row-by-row tree of the terminal grid for VoiceOver and assistive technology."
      ariaLabel="Terminal screen reader support"
      checked={$interfaceStore.terminalScreenReader}
      onchange={(next) => interfaceStore.setTerminalScreenReader(next)}
    />
  </section>
{/if}
