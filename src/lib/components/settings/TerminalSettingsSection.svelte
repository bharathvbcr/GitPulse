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
  import SettingSegment from "../SettingSegment.svelte";
  import SettingToggle from "../SettingToggle.svelte";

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

  const SCROLLBACK_PRESETS = [2000, 4000, 10000, 25000] as const;
  const SCROLLBACK_OPTIONS: readonly { value: string; label: string; title: string }[] =
    SCROLLBACK_PRESETS.map((rows) => ({
      value: String(rows),
      label: rows.toLocaleString("en-US"),
      title: `Keep ${rows.toLocaleString("en-US")} rows of history`,
    }));

  const isMac = $derived($hostPlatform.os === "macos");
</script>

{#if part === "dock"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Dock &amp; default launcher</h3>
    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">Dock placement</div>
        <p class="text-micro text-textMuted">Choose where the integrated terminal panel anchors.</p>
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
        aria-label="Default new tab"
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
  <section class="gp-card p-4 flex flex-col gap-4">
    <h3 class="gp-label">Typography &amp; scrollback</h3>
    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">Font size</div>
        <p class="text-micro text-textMuted">Monospace text size inside terminal panes.</p>
      </div>
      <div class="flex items-center gap-2.5">
        <input
          type="range"
          aria-label="Terminal font size"
          min={TERMINAL_FONT_MIN}
          max={TERMINAL_FONT_MAX}
          step={1}
          value={$interfaceStore.terminalFontSize}
          oninput={(e) => interfaceStore.setTerminalFontSize(Number((e.currentTarget as HTMLInputElement).value))}
        />
        <span class="text-xs font-medium text-textPrimary tabular-nums w-9 text-right">
          {$interfaceStore.terminalFontSize}px
        </span>
      </div>
    </div>

    <div class="flex flex-col gap-2">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <div class="text-xs font-medium text-textPrimary">Shell scrollback (rows)</div>
          <p class="text-micro text-textMuted">Maximum lines retained in interactive shells.</p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <SettingSegment
            ariaLabel="Shell terminal scrollback rows"
            options={SCROLLBACK_OPTIONS}
            value={String($interfaceStore.terminalScrollback)}
            onselect={(rows) => interfaceStore.setTerminalScrollback(Number(rows))}
          />
          <input
            type="number"
            aria-label="Custom shell scrollback rows"
            class="gp-field text-xs w-24 tabular-nums"
            data-size="sm"
            min={TERMINAL_SCROLLBACK_MIN}
            max={TERMINAL_SCROLLBACK_MAX}
            placeholder={String(TERMINAL_SCROLLBACK_DEFAULT)}
            value={$interfaceStore.terminalScrollback}
            onchange={(e) => interfaceStore.setTerminalScrollback(Number((e.currentTarget as HTMLInputElement).value))}
          />
        </div>
      </div>
    </div>

    <div class="flex flex-col gap-2">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div>
          <div class="text-xs font-medium text-textPrimary">Agent scrollback (rows)</div>
          <p class="text-micro text-textMuted">Maximum lines retained in agent output buffers.</p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <SettingSegment
            ariaLabel="Agent terminal scrollback rows"
            options={SCROLLBACK_OPTIONS}
            value={String($interfaceStore.terminalAgentScrollback)}
            onselect={(rows) => interfaceStore.setTerminalAgentScrollback(Number(rows))}
          />
          <input
            type="number"
            aria-label="Custom agent scrollback rows"
            class="gp-field text-xs w-24 tabular-nums"
            data-size="sm"
            min={TERMINAL_SCROLLBACK_MIN}
            max={TERMINAL_SCROLLBACK_MAX}
            placeholder={String(TERMINAL_AGENT_SCROLLBACK_DEFAULT)}
            value={$interfaceStore.terminalAgentScrollback}
            onchange={(e) => interfaceStore.setTerminalAgentScrollback(Number((e.currentTarget as HTMLInputElement).value))}
          />
        </div>
      </div>
    </div>

    <p class="text-micro text-textMuted">
      Every terminal holds about twelve bytes per column per row whether or not the row has text (roughly 12 MB for
      5,000 rows at 200 columns), and visited repository terminals stay open, so agents default to 4,000. Lowering a
      value trims open terminals at once.
    </p>
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-2">
    <h3 class="gp-label">Input &amp; rendering</h3>
    <SettingToggle
      label="Select to copy in terminals"
      description="Selecting text in a terminal copies it to your clipboard on mouse release, stripping trailing padding. Applies to open terminals at once."
      ariaLabel="Select to copy in terminals"
      checked={$interfaceStore.terminalCopyOnSelect}
      onchange={(next) => interfaceStore.setTerminalCopyOnSelect(next)}
    />
    <SettingToggle
      label="Prompt box under agent terminals"
      description="Adds a text field under Claude, Codex and other agent sessions for dictation and proofreading. Return sends what you wrote to the agent."
      ariaLabel="Prompt box under agent terminals"
      checked={$interfaceStore.terminalAgentComposer}
      onchange={(next) => interfaceStore.setTerminalAgentComposer(next)}
    />
    <SettingToggle
      label={isMac ? "Option as Meta in terminals" : "Alt as Meta in terminals"}
      description={isMac
        ? "Option+B and Option+F move by word and Option+key reaches shell and agent shortcuts instead of typing a symbol. Turn off if your keyboard layout types characters with Option."
        : "Treat the Alt key as Meta for shell and agent shortcuts. Applies to open terminals at once."}
      ariaLabel={isMac ? "Option as Meta in terminals" : "Alt as Meta in terminals"}
      checked={$interfaceStore.terminalOptionAsMeta}
      onchange={(next) => interfaceStore.setTerminalOptionAsMeta(next)}
    />
    <SettingToggle
      label="Smooth mouse-wheel scrolling in terminals"
      description="A mouse-wheel notch glides over a moment instead of jumping several rows. A trackpad always scrolls directly, and reduced motion turns the glide off."
      ariaLabel="Smooth mouse-wheel scrolling in terminals"
      checked={$interfaceStore.terminalSmoothWheel}
      onchange={(next) => interfaceStore.setTerminalSmoothWheel(next)}
    />
    <SettingToggle
      label="GPU terminal rendering"
      description="Draws visible terminals with WebGL hardware acceleration instead of page elements, keeping continuously redrawing agents off the main thread."
      ariaLabel="GPU terminal rendering"
      checked={$interfaceStore.terminalGpu}
      onchange={(next) => interfaceStore.setTerminalGpu(next)}
    />
    <SettingToggle
      label="Terminal screen reader support"
      description="Builds an accessible row-by-row tree of the terminal grid (VoiceOver) and announces new output. Off by default because rebuilding on continuous output costs CPU."
      ariaLabel="Terminal screen reader support"
      checked={$interfaceStore.terminalScreenReader}
      onchange={(next) => interfaceStore.setTerminalScreenReader(next)}
    />
  </section>
{/if}
