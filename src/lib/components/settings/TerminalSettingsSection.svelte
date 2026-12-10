<script lang="ts">
  import { interfaceStore, type TerminalDockPosition } from "../../stores/interfaceStore";
  import { SESSION_TYPES } from "../../terminal/tabs";
  import {
    TERMINAL_AGENT_SCROLLBACK_DEFAULT,
    TERMINAL_CONTRAST_MAX,
    TERMINAL_CONTRAST_MIN,
    TERMINAL_FONT_MAX,
    TERMINAL_FONT_MIN,
    TERMINAL_LINE_HEIGHT_MAX,
    TERMINAL_LINE_HEIGHT_MIN,
    TERMINAL_SCROLLBACK_DEFAULT,
    TERMINAL_SCROLLBACK_MAX,
    TERMINAL_SCROLLBACK_MIN,
    type TerminalAnsiPreset,
    type TerminalCursorStyle,
  } from "../../terminal/viewControls";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { DEFAULT_MONO_STACK, fontStack, isFamilyInstalled, normalizeFamily } from "../../ui/appearance/fonts";
  import Checkbox from "../Checkbox.svelte";
  import SettingRow from "../SettingRow.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import Slider from "../Slider.svelte";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row, so a
   * search lands on the card it matched and each card gets its own pill; the
   * four share one lazily loaded chunk.
   */
  let { part }: { part: "dock" | "display" | "type" | "input" } = $props();

  const DOCK_POSITIONS: readonly { value: TerminalDockPosition; label: string; title: string }[] = [
    { value: "bottom", label: "Bottom", title: "Dock beneath the active workspace pane" },
    { value: "right", label: "Right", title: "Dock beside the active workspace pane" },
  ];

  const ANSI_PRESET_OPTIONS: readonly { value: TerminalAnsiPreset; label: string; title: string }[] = [
    { value: "theme", label: "Match Theme", title: "Use the active preset or theme ANSI palette" },
    { value: "high-contrast", label: "High Contrast", title: "Boosted 16-color ANSI palette for maximum legibility" },
    { value: "classic", label: "Classic", title: "Traditional 16-color ANSI palette" },
  ];

  const CURSOR_STYLE_OPTIONS: readonly { value: TerminalCursorStyle; label: string; title: string }[] = [
    { value: "block", label: "Block", title: "Solid block cursor" },
    { value: "bar", label: "Bar", title: "Vertical beam cursor" },
    { value: "underline", label: "Underline", title: "Horizontal underline cursor" },
  ];

  const ANSI_NORMAL_SWATCHES = [
    { key: "black", label: "Black", token: "--gp-ansi-black" },
    { key: "red", label: "Red", token: "--gp-ansi-red" },
    { key: "green", label: "Green", token: "--gp-ansi-green" },
    { key: "yellow", label: "Yellow", token: "--gp-ansi-yellow" },
    { key: "blue", label: "Blue", token: "--gp-ansi-blue" },
    { key: "magenta", label: "Magenta", token: "--gp-ansi-magenta" },
    { key: "cyan", label: "Cyan", token: "--gp-ansi-cyan" },
    { key: "white", label: "White", token: "--gp-ansi-white" },
  ] as const;

  const ANSI_BRIGHT_SWATCHES = [
    { key: "brightBlack", label: "Bright Black", token: "--gp-ansi-bright-black" },
    { key: "brightRed", label: "Bright Red", token: "--gp-ansi-bright-red" },
    { key: "brightGreen", label: "Bright Green", token: "--gp-ansi-bright-green" },
    { key: "brightYellow", label: "Bright Yellow", token: "--gp-ansi-bright-yellow" },
    { key: "brightBlue", label: "Bright Blue", token: "--gp-ansi-bright-blue" },
    { key: "brightMagenta", label: "Bright Magenta", token: "--gp-ansi-bright-magenta" },
    { key: "brightCyan", label: "Bright Cyan", token: "--gp-ansi-bright-cyan" },
    { key: "brightWhite", label: "Bright White", token: "--gp-ansi-bright-white" },
  ] as const;

  const storedTermFont = $derived($interfaceStore.terminalFontFamily);
  let fontDraft = $state("");
  let fontInvalid = $state(false);
  $effect(() => {
    fontDraft = storedTermFont;
    fontInvalid = false;
  });

  function commitTermFont(text: string) {
    const family = normalizeFamily(text);
    if (family === null) {
      fontInvalid = true;
      return;
    }
    fontInvalid = false;
    interfaceStore.setTerminalFontFamily(family);
  }

  const termFontInstalled = $derived(
    storedTermFont === "" ? null : isFamilyInstalled(storedTermFont),
  );

  const previewFontStack = $derived(
    storedTermFont !== ""
      ? fontStack(storedTermFont, `var(--gp-font-mono, ${DEFAULT_MONO_STACK})`)
      : `var(--gp-font-mono, ${DEFAULT_MONO_STACK})`,
  );

  const contrastLabel = $derived(
    $interfaceStore.terminalMinimumContrastRatio <= 1
      ? "Off (1:1)"
      : `${$interfaceStore.terminalMinimumContrastRatio.toFixed(1)}:1`,
  );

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
    <SettingRow
      label="Default new tab"
      description={`Session type started by + and ${shortcutTextLabel("⌃`", $hostPlatform.os)} when empty.`}
    >
      {#snippet children({ id, describedBy })}
        <select
          {id}
          aria-describedby={describedBy}
          class="gp-select text-xs"
          value={$interfaceStore.terminalLauncher}
          onchange={(e) => interfaceStore.setTerminalLauncher((e.currentTarget as HTMLSelectElement).value as any)}
        >
          {#each SESSION_TYPES as st (st.kind)}
            <option value={st.kind}>{st.label}</option>
          {/each}
        </select>
      {/snippet}
    </SettingRow>
  </section>
{:else if part === "display"}
  <section class="gp-card p-4 flex flex-col gap-4">
    <div class="flex items-center justify-between gap-2">
      <h3 class="gp-label">Display &amp; Palette</h3>
      <span class="text-micro text-textMuted tabular-nums">
        {$interfaceStore.terminalFontSize}px · {$interfaceStore.terminalLineHeight.toFixed(2)}× · Contrast {contrastLabel}
      </span>
    </div>

    <!-- Pure HTML/CSS live terminal preview strip (no xterm instance mounted in Settings). -->
    <div
      class="term-preview"
      data-terminal-preview
      aria-label="Live terminal display preview"
      style:font-family={previewFontStack}
      style:font-size={`${$interfaceStore.terminalFontSize}px`}
      style:line-height={String($interfaceStore.terminalLineHeight)}
    >
      <div class="term-preview-lines">
        <div class="term-preview-line">
          <span style="color: var(--gp-ansi-cyan)">~/gitpulse</span>
          <span style="color: var(--gp-ansi-magenta)"> on </span>
          <span style="color: var(--gp-ansi-bright-green)">main</span>
          <span style="color: var(--gp-ansi-yellow)"> [2!]</span>
          <span style="color: var(--gp-ansi-bright-blue)"> $</span>
          <span style="color: var(--gp-ansi-bright-white)"> git status -sb</span>
        </div>
        <div class="term-preview-line">
          <span style="color: var(--gp-ansi-green)">A </span>
          <span style="color: var(--gp-ansi-white)">src/lib/ui/appearance/presets.ts</span>
          <span style="color: var(--gp-ansi-bright-black)"> # 21 ANSI tables</span>
        </div>
        <div class="term-preview-line">
          <span style="color: var(--gp-ansi-red)">M </span>
          <span style="color: var(--gp-ansi-bright-red)">2 errors</span>
          <span style="color: var(--gp-ansi-bright-black)"> · </span>
          <span style="color: var(--gp-ansi-bright-yellow)">1 warning</span>
          <span style="color: var(--gp-ansi-bright-black)"> · </span>
          <span style="color: var(--gp-ansi-bright-cyan)">16 colors ready</span>
        </div>
        <div class="term-preview-line">
          <span style="color: var(--gp-ansi-blue)">➜</span>
          <span style="color: var(--gp-ansi-bright-magenta)"> waylode</span>
          <span class="term-preview-prompt-cmd">
            <span> npm test</span><span
              class="term-preview-cursor"
              data-cursor-style={$interfaceStore.terminalCursorStyle}
              data-cursor-blink={$interfaceStore.terminalCursorBlink ? "on" : "off"}
              aria-hidden="true"
            >&nbsp;</span>
          </span>
        </div>
      </div>

      <div class="term-swatch-grid" aria-label="16-color ANSI palette swatches">
        <div class="term-swatch-row">
          <span class="term-swatch-caption">Normal</span>
          <div class="term-swatches">
            {#each ANSI_NORMAL_SWATCHES as swatch (swatch.key)}
              <span
                class="term-swatch"
                data-ansi-swatch={swatch.key}
                title={`${swatch.label} (${swatch.token})`}
                style:background-color={`var(${swatch.token})`}
              ></span>
            {/each}
          </div>
        </div>
        <div class="term-swatch-row">
          <span class="term-swatch-caption">Bright</span>
          <div class="term-swatches">
            {#each ANSI_BRIGHT_SWATCHES as swatch (swatch.key)}
              <span
                class="term-swatch"
                data-ansi-swatch={swatch.key}
                title={`${swatch.label} (${swatch.token})`}
                style:background-color={`var(${swatch.token})`}
              ></span>
            {/each}
          </div>
        </div>
      </div>
    </div>

    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">ANSI palette</div>
        <p class="text-micro text-textMuted">Match the active appearance preset, or override with High Contrast or Classic.</p>
      </div>
      <SettingSegment
        options={ANSI_PRESET_OPTIONS}
        value={$interfaceStore.terminalAnsiPreset}
        ariaLabel="Terminal ANSI palette"
        onselect={(preset) => interfaceStore.setTerminalAnsiPreset(preset)}
      />
    </div>

    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">Cursor style</div>
        <p class="text-micro text-textMuted">Shape of the cursor rendered in live terminal sessions.</p>
      </div>
      <SettingSegment
        options={CURSOR_STYLE_OPTIONS}
        value={$interfaceStore.terminalCursorStyle}
        ariaLabel="Terminal cursor style"
        onselect={(style) => interfaceStore.setTerminalCursorStyle(style)}
      />
    </div>

    <Checkbox
      label="Blink cursor"
      checked={$interfaceStore.terminalCursorBlink}
      onchange={(next) => interfaceStore.setTerminalCursorBlink(next)}
    />

    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">
          Minimum contrast ratio ({contrastLabel})
        </div>
        <p class="text-micro text-textMuted">Automatically boosts low-contrast ANSI text in xterm (1 disables, 4.5 WCAG AA, 7 AAA).</p>
      </div>
      <input
        type="range"
        aria-label="Terminal minimum contrast ratio"
        min={TERMINAL_CONTRAST_MIN}
        max={TERMINAL_CONTRAST_MAX}
        step={0.5}
        value={$interfaceStore.terminalMinimumContrastRatio}
        oninput={(e) =>
          interfaceStore.setTerminalMinimumContrastRatio(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>

    <div class="flex items-center justify-between gap-4">
      <div>
        <div class="text-xs font-medium text-textPrimary">
          Line height ({$interfaceStore.terminalLineHeight.toFixed(2)}×)
        </div>
        <p class="text-micro text-textMuted">Vertical spacing multiplier between terminal rows.</p>
      </div>
      <input
        type="range"
        aria-label="Terminal line height"
        min={TERMINAL_LINE_HEIGHT_MIN}
        max={TERMINAL_LINE_HEIGHT_MAX}
        step={0.05}
        value={$interfaceStore.terminalLineHeight}
        oninput={(e) =>
          interfaceStore.setTerminalLineHeight(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </div>

    <div class="flex flex-col gap-1.5">
      <div class="flex items-center justify-between gap-4">
        <div>
          <div class="text-xs font-medium text-textPrimary">Terminal font family</div>
          <p class="text-micro text-textMuted">Optional local monospace family; leave blank to inherit the global code font.</p>
        </div>
        <div class="flex items-center gap-2">
          <input
            type="text"
            aria-label="Terminal font family"
            class="gp-field text-xs w-44"
            data-size="sm"
            placeholder="Inherit code font"
            value={fontDraft}
            oninput={(e) => {
              fontDraft = (e.currentTarget as HTMLInputElement).value;
              fontInvalid = false;
            }}
            onblur={() => commitTermFont(fontDraft)}
            onkeydown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                commitTermFont(fontDraft);
              }
            }}
          />
          {#if storedTermFont !== ""}
            <button
              type="button"
              class="gp-btn text-xs"
              data-size="sm"
              onclick={() => interfaceStore.setTerminalFontFamily("")}
            >
              Reset
            </button>
          {/if}
        </div>
      </div>
      {#if fontInvalid}
        <p class="text-micro text-danger">Use a plain font family name (letters, digits, spaces, hyphens).</p>
      {:else if termFontInstalled === false}
        <p class="text-micro text-textMuted">“{storedTermFont}” wasn’t detected locally; falling back to the system monospace stack.</p>
      {/if}
    </div>
  </section>
{:else if part === "type"}
  <section class="gp-card p-4 flex flex-col gap-4">
    <h3 class="gp-label">Typography &amp; Buffer</h3>
    <div data-testid="terminal-font-size">
      <Slider
        label="Terminal font size"
        min={TERMINAL_FONT_MIN}
        max={TERMINAL_FONT_MAX}
        step={1}
        value={$interfaceStore.terminalFontSize}
        format={(n) => `${n}px`}
        oninput={(next) => interfaceStore.setTerminalFontSize(next)}
      />
    </div>
    <div class="flex flex-col gap-2" data-testid="terminal-scrollback">
      <SettingRow label={`Shell scrollback (${$interfaceStore.terminalScrollback.toLocaleString("en-US")} rows)`}>
        {#snippet children({ id })}
          <input
            {id}
            type="number"
            class="gp-field text-xs w-28"
            data-size="sm"
            min={TERMINAL_SCROLLBACK_MIN}
            max={TERMINAL_SCROLLBACK_MAX}
            placeholder={String(TERMINAL_SCROLLBACK_DEFAULT)}
            value={$interfaceStore.terminalScrollback}
            onchange={(e) => interfaceStore.setTerminalScrollback(Number((e.currentTarget as HTMLInputElement).value))}
          />
        {/snippet}
      </SettingRow>
      <SettingSegment
        ariaLabel="Shell terminal scrollback presets"
        options={TERMINAL_SCROLLBACK_OPTIONS}
        value={String($interfaceStore.terminalScrollback)}
        onselect={(rows) => interfaceStore.setTerminalScrollback(Number(rows))}
      />
      <SettingRow label={`Agent session scrollback (${$interfaceStore.terminalAgentScrollback.toLocaleString("en-US")} rows)`}>
        {#snippet children({ id })}
          <input
            {id}
            type="number"
            class="gp-field text-xs w-28"
            data-size="sm"
            min={TERMINAL_SCROLLBACK_MIN}
            max={TERMINAL_SCROLLBACK_MAX}
            placeholder={String(TERMINAL_AGENT_SCROLLBACK_DEFAULT)}
            value={$interfaceStore.terminalAgentScrollback}
            onchange={(e) => interfaceStore.setTerminalAgentScrollback(Number((e.currentTarget as HTMLInputElement).value))}
          />
        {/snippet}
      </SettingRow>
      <SettingSegment
        ariaLabel="Agent terminal scrollback presets"
        options={TERMINAL_SCROLLBACK_OPTIONS}
        value={String($interfaceStore.terminalAgentScrollback)}
        onselect={(rows) => interfaceStore.setTerminalAgentScrollback(Number(rows))}
      />
      <p class="text-micro text-textMuted">
        Rows of history each terminal keeps. Every terminal holds about twelve bytes per column per row whether or not
        the row has text (roughly 12 MB for 5,000 rows at 200 columns), and the terminals of every repository tab you
        have visited stay open, so agents default to 4,000. Lowering a value trims open terminals at once.
      </p>
    </div>
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Input &amp; Rendering</h3>
    <Checkbox
      label="Copy selected text automatically"
      description="On by default. Selecting text in a terminal copies it to your clipboard on mouse release, stripping trailing padding. Applies to open terminals at once, and can also be toggled per pane from the terminal context menu."
      checked={$interfaceStore.terminalCopyOnSelect}
      onchange={(next) => interfaceStore.setTerminalCopyOnSelect(next)}
    />
    <Checkbox
      label="Prompt box under agent terminals (for dictation and proofreading)"
      description="Off by default. Adds a text field under Claude, Codex and other agent sessions where dictation, proofreading and writing tools work; Return sends what you wrote. Applies to open sessions at once."
      checked={$interfaceStore.terminalAgentComposer}
      onchange={(next) => interfaceStore.setTerminalAgentComposer(next)}
    />
    <Checkbox
      label={`Treat ${$hostPlatform.os === "macos" ? "Option" : "Alt"} as Meta`}
      description="On by default. Moves by word (Option+B/F) and reaches shell and agent shortcuts instead of typing a symbol. Turn it off if your keyboard layout types characters like @ with Option. Applies to open terminals at once."
      checked={$interfaceStore.terminalOptionAsMeta}
      onchange={(next) => interfaceStore.setTerminalOptionAsMeta(next)}
    />
    <Checkbox
      label="Smooth wheel scrolling"
      description="On by default. A mouse-wheel notch glides over a moment instead of jumping several rows. Trackpads always scroll directly, and Reduce Motion turns the glide off. Applies to open terminals at once."
      checked={$interfaceStore.terminalSmoothWheel}
      onchange={(next) => interfaceStore.setTerminalSmoothWheel(next)}
    />
    <Checkbox
      label="Hardware-accelerated WebGL terminal renderer"
      description="On by default. Draws visible terminals with WebGL instead of page elements, keeping continuously redrawing agents off the main thread. Turn it off if terminal text draws wrongly on your graphics hardware."
      checked={$interfaceStore.terminalGpu}
      onchange={(next) => interfaceStore.setTerminalGpu(next)}
    />
    <Checkbox
      label="Screen-reader accessibility tree (VoiceOver)"
      description="Off by default. Builds an accessible row-by-row tree of the terminal grid and announces new output to assistive technology, at some CPU cost on sessions that print continuously."
      checked={$interfaceStore.terminalScreenReader}
      onchange={(next) => interfaceStore.setTerminalScreenReader(next)}
    />
  </section>
{/if}

<style>
  .term-preview {
    background: var(--bg-terminal);
    color: var(--text-primary);
    border: 1px solid rgb(var(--c-border) / 0.35);
    border-radius: var(--gp-r-sm);
    padding: 12px 14px;
    display: flex;
    flex-direction: column;
    gap: 10px;
    overflow: hidden;
    user-select: none;
  }

  .term-preview-lines {
    display: flex;
    flex-direction: column;
    white-space: pre-wrap;
    word-break: break-word;
  }

  .term-preview-line {
    min-height: 1em;
  }

  .term-preview-prompt-cmd {
    display: inline-flex;
    align-items: center;
  }

  .term-preview-cursor {
    display: inline-block;
    width: 0.62em;
    height: 1.05em;
    margin-left: 1px;
    vertical-align: text-bottom;
    background: var(--accent-color);
    border-radius: 0;
  }

  .term-preview-cursor[data-cursor-style="bar"] {
    width: 2px;
  }

  .term-preview-cursor[data-cursor-style="underline"] {
    width: 0.65em;
    height: 2px;
    align-self: flex-end;
    margin-bottom: 1px;
  }

  .term-preview-cursor[data-cursor-blink="on"] {
    animation: term-preview-cursor-blink calc(var(--gp-dur-emphasis) * 2.2) steps(1, end) infinite;
  }

  @keyframes term-preview-cursor-blink {
    0%, 54% {
      opacity: 1;
    }
    55%, 100% {
      opacity: 0;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .term-preview-cursor[data-cursor-blink="on"] {
      animation: none;
    }
  }

  .term-swatch-grid {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding-top: 8px;
    border-top: 1px solid rgb(var(--c-border) / 0.35);
  }

  .term-swatch-row {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .term-swatch-caption {
    width: 44px;
    flex-shrink: 0;
    font-family: var(--gp-font-ui);
    font-size: var(--text-micro);
    line-height: 1.2;
    color: var(--text-muted);
    letter-spacing: 0.02em;
  }

  .term-swatches {
    display: grid;
    grid-template-columns: repeat(8, minmax(0, 1fr));
    gap: 5px;
    flex: 1;
  }

  .term-swatch {
    height: 14px;
    border-radius: var(--gp-r-xs);
    border: 1px solid rgb(var(--c-border) / 0.35);
  }
</style>
