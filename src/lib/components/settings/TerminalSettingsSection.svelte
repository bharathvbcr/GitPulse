<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { interfaceStore, PANE_VEIL_MAX, type ScreenReaderMode, type TerminalDockPosition, type TerminalReopenSplits } from "../../stores/interfaceStore";
  import { describeTerminalEngines, terminalEngineStatus } from "../../terminal/engineStatus";
  import { SESSION_TYPES } from "../../terminal/tabs";
  import { TERMINAL_FONT_MAX, TERMINAL_FONT_MIN, TERMINAL_SCROLLBACK_MAX } from "../../terminal/viewControls";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { osScreenReaderState, screenReaderActive } from "../../ui/screenReader";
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

  const REOPEN_SPLITS: readonly { value: TerminalReopenSplits; label: string; title: string }[] = [
    { value: "ask", label: "Offer to reopen", title: "Nothing opens until you choose it in the split layouts menu" },
    { value: "shells", label: "Reopen shells", title: "Splits made only of shells and files open by themselves" },
  ];

  const SCREEN_READER_OPTIONS: readonly { value: ScreenReaderMode; label: string; title: string }[] = [
    { value: "auto", label: "Auto", title: "Follow the system's screen reader (VoiceOver)" },
    { value: "on", label: "On", title: "Always build the accessible terminal tree and show the command input bar under plain shells" },
    { value: "off", label: "Off", title: "Keep screen reader mode off, even while a screen reader is running" },
  ];

  const SCROLLBACK_PRESETS = [500, 1000, 2000, 4000, 5000, 10000, 20000, TERMINAL_SCROLLBACK_MAX];

  /** The presets, and the value in use when it is none of them: this used to be a number field. */
  function scrollbackOptions(current: number): { value: string; label: string; title: string }[] {
    return [...new Set([...SCROLLBACK_PRESETS, current])]
      .sort((a, b) => a - b)
      .map((rows) => ({
        value: String(rows),
        label: rows.toLocaleString("en-US"),
        title: `Keep ${rows.toLocaleString("en-US")} rows of history`,
      }));
  }
  const shellScrollback = $derived(scrollbackOptions($interfaceStore.terminalScrollback));
  const agentScrollback = $derived(scrollbackOptions($interfaceStore.terminalAgentScrollback));

  const enginesNow = $derived(describeTerminalEngines($terminalEngineStatus));
  const metaKey = $derived($hostPlatform.os === "macos" ? "Option" : "Alt");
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
        aria-label="Default new tab"
        value={$interfaceStore.terminalLauncher}
        onchange={(e) => interfaceStore.setTerminalLauncher((e.currentTarget as HTMLSelectElement).value as any)}
      >
        {#each SESSION_TYPES as st (st.kind)}
          <option value={st.kind}>{st.label}</option>
        {/each}
      </select>
    </div>
    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">Splits after a restart</div>
        <p class="text-micro text-textMuted">Reopen shells opens splits made only of shells and files by itself. Splits with an agent or a saved launcher always wait for you.</p>
      </div>
      <SettingSegment
        options={REOPEN_SPLITS}
        value={$interfaceStore.terminalReopenSplits}
        ariaLabel="Splits after a restart"
        onselect={(next) => interfaceStore.setTerminalReopenSplits(next)}
      />
    </div>
  </section>
{:else if part === "type"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Typography &amp; Buffer</h3>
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
      <div class="text-meta text-textMuted">Terminal scrollback: shells (rows)</div>
      <SettingSegment
        ariaLabel="Shell terminal scrollback rows"
        options={shellScrollback}
        value={String($interfaceStore.terminalScrollback)}
        onselect={(rows) => interfaceStore.setTerminalScrollback(Number(rows))}
      />
      <div class="text-meta text-textMuted">Terminal scrollback: agents and task runs (rows)</div>
      <SettingSegment
        ariaLabel="Agent terminal scrollback rows"
        options={agentScrollback}
        value={String($interfaceStore.terminalAgentScrollback)}
        onselect={(rows) => interfaceStore.setTerminalAgentScrollback(Number(rows))}
      />
      <p class="text-micro text-textMuted">
        Rows of history each terminal keeps. Every terminal holds about twelve bytes per column per row whether or
        not the row has text (roughly 12 MB for 5,000 rows at 200 columns), and the terminals of every repository
        tab you have visited stay open, so agents default to 4,000. Lowering a value trims open terminals at once.
      </p>
    </div>
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Input &amp; Rendering</h3>
    <div>
      <SettingToggle
        label="Select to copy in terminals"
        description="Selecting text in a terminal copies it to your clipboard on mouse release, stripping trailing padding."
        ariaLabel="Select to copy in terminals"
        checked={$interfaceStore.terminalCopyOnSelect}
        onchange={(next) => interfaceStore.setTerminalCopyOnSelect(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Applies to open terminals at once. You can also toggle it per pane from the terminal context
        menu or tab options.
      </p>
    </div>

    <div>
      <SettingToggle
        label="Prompt box under agent terminals"
        description="Adds a text field under Claude, Codex and other agent sessions. Return sends what you wrote to the agent, as if you had typed it."
        ariaLabel="Prompt box under agent terminals"
        checked={$interfaceStore.terminalAgentComposer}
        onchange={(next) => interfaceStore.setTerminalAgentComposer(next)}
      />
      <p class="text-micro text-textMuted">
        Off by default. A terminal's input line is not a text field, so dictation, proofreading and other tools that
        edit the focused field cannot work inside it; they work in this box. Applies to open sessions at once, and
        can be toggled from the tab options of an agent tab.
      </p>
    </div>

    <div>
      <SettingToggle
        label={`${metaKey} as Meta in terminals`}
        description={`${metaKey}+B and ${metaKey}+F move by word and ${metaKey}+key reaches shell and agent shortcuts, instead of typing a symbol.`}
        ariaLabel={`${metaKey} as Meta in terminals`}
        checked={$interfaceStore.terminalOptionAsMeta}
        onchange={(next) => interfaceStore.setTerminalOptionAsMeta(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Turn it off if your keyboard layout types a character with {metaKey}, such as @ on a German
        layout: with it on, that character cannot be typed inside a terminal. {metaKey}-click still selects text in
        programs that capture the mouse. Applies to open terminals at once.
      </p>
    </div>

    <div>
      <SettingToggle
        label="Smooth mouse-wheel scrolling in terminals"
        description="A mouse-wheel notch glides over a moment instead of jumping several rows."
        ariaLabel="Smooth mouse-wheel scrolling in terminals"
        checked={$interfaceStore.terminalSmoothWheel}
        onchange={(next) => interfaceStore.setTerminalSmoothWheel(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. A trackpad always scrolls directly, and a system setting for reduced motion turns the glide
        off whatever this says. Applies to open terminals at once.
      </p>
    </div>

    <div>
      <SettingToggle
        label="Programming font ligatures"
        description="Joins character pairs such as -> and != into one shape, if your terminal font has ligatures."
        ariaLabel="Programming font ligatures"
        checked={$interfaceStore.terminalLigatures}
        onchange={(next) => interfaceStore.setTerminalLigatures(next)}
      />
      <p class="text-micro text-textMuted">
        Off by default. Works in terminals on the standard engine, and applies to those at once. The Rust terminal
        engine does not use it.
      </p>
    </div>

    <div>
      <div class="flex items-center justify-between gap-4">
        <div class="text-xs font-medium text-textPrimary">
          Dim unselected split panes ({$interfaceStore.unfocusedPaneVeil > 0
            ? `${Math.round($interfaceStore.unfocusedPaneVeil * 100)}%`
            : "Off"})
        </div>
        <input
          type="range"
          aria-label="Dim unselected split panes"
          min={0}
          max={PANE_VEIL_MAX}
          step={0.01}
          value={$interfaceStore.unfocusedPaneVeil}
          oninput={(e) => interfaceStore.setUnfocusedPaneVeil(Number((e.currentTarget as HTMLInputElement).value))}
        />
      </div>
      <p class="text-micro text-textMuted">
        12% by default; all the way left turns it off. The selected pane is never dimmed. Applies to open splits at
        once.
      </p>
    </div>

    <div>
      <SettingToggle
        label="GPU terminal rendering"
        description="Draws the terminals you can see with WebGL instead of page elements, which keeps a continuously redrawing agent off the interface's main thread."
        ariaLabel="GPU terminal rendering"
        checked={$interfaceStore.terminalGpu}
        onchange={(next) => interfaceStore.setTerminalGpu(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Turn it off if terminal text draws wrongly on your graphics hardware. A terminal whose GPU
        context is lost goes back to the ordinary renderer for the rest of its life on its own.
      </p>
    </div>

    <div>
      <SettingToggle
        label="Rust terminal engine"
        description="Reads, scrolls and draws terminals on their own thread, so a busy window doesn't make them stutter."
        ariaLabel="Rust terminal engine"
        checked={$interfaceStore.terminalRustEngine}
        onchange={(next) => interfaceStore.setTerminalRustEngine(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Applies to terminals you open from now on. With the screen-reader tree on, with GPU drawing
        off, or on graphics hardware it can't use, a terminal gets the standard engine. So does one whose engine
        stops: its program keeps running, but only its newest 512 KiB of output comes back, and nothing from a
        session on another machine or one that has ended.
      </p>
      {#if enginesNow}<p class="text-micro text-textMuted" role="status" data-terminal-engines>{enginesNow}</p>{/if}
    </div>

    <div class="flex flex-col gap-1.5">
      <div class="flex items-center justify-between gap-2">
        <div class="text-xs font-medium text-textPrimary">Screen reader mode</div>
        <span class="text-micro text-textMuted" data-testid="screen-reader-effective-status">
          {#if $screenReaderActive}
            Active{$interfaceStore.screenReaderMode === "auto" && $osScreenReaderState === "active" ? " (OS detected)" : ""}
          {:else}
            Inactive
          {/if}
        </span>
      </div>
      <SettingSegment
        ariaLabel="Screen reader mode"
        options={SCREEN_READER_OPTIONS}
        value={$interfaceStore.screenReaderMode}
        onselect={(mode) => interfaceStore.setScreenReaderMode(mode)}
      />
      <p class="text-micro text-textMuted">
        Builds an accessible row-by-row tree of the terminal grid and announces new output. Without it the terminal
        is a picture of text to assistive technology. Plain shells also get a command input bar under the terminal,
        with direct input for full-screen programs. Agent sessions have their own field: the prompt box above. Auto
        turns this on when VoiceOver is running. The tree is rebuilt as output arrives, which costs time on a
        session that prints continuously.
      </p>
    </div>
  </section>
{/if}
