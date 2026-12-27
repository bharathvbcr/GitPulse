<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { interfaceStore, type TerminalDockPosition, type TerminalReopenSplits } from "../../stores/interfaceStore";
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

  const DOCK_POSITIONS: readonly { value: TerminalDockPosition; label: string; title: string }[] = [
    { value: "bottom", label: "Bottom", title: "Dock beneath the active workspace pane" },
    { value: "right", label: "Right", title: "Dock beside the active workspace pane" },
  ];

  const REOPEN_SPLITS: readonly { value: TerminalReopenSplits; label: string; title: string }[] = [
    { value: "ask", label: "Offer to reopen", title: "Nothing opens until you choose it in the split layouts menu" },
    { value: "shells", label: "Reopen shells", title: "Splits made only of shells and files open by themselves" },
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
        aria-label="Shell scrollback rows"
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
        aria-label="Agent session scrollback rows"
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
      label="Rust terminal engine (new terminals)"
      checked={$interfaceStore.terminalRustEngine}
      onchange={(next) => interfaceStore.setTerminalRustEngine(next)}
    />
    <Checkbox
      label="Screen-reader accessibility tree (VoiceOver)"
      checked={$interfaceStore.terminalScreenReader}
      onchange={(next) => interfaceStore.setTerminalScreenReader(next)}
    />
  </section>
{/if}
