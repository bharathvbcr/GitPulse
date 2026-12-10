<script lang="ts">
  import { interfaceStore } from "../../stores/interfaceStore";
  import KeybindingsSettings from "../KeybindingsSettings.svelte";
  import LazyMount from "../LazyMount.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import SettingToggle from "../SettingToggle.svelte";

  const loadTerminalSection = () => import("./TerminalSettingsSection.svelte");

  let {
    active = false,
    shown,
  }: {
    active?: boolean;
    shown: (id: string) => boolean;
  } = $props();

  const any = (ids: readonly string[]): boolean => ids.some(shown);
  const prefs = $derived($interfaceStore);

  const TERMINAL_SCROLLBACK_OPTIONS: readonly { value: string; label: string; title: string }[] =
    [500, 1000, 2000, 4000, 5000, 10000, 20000].map((rows) => ({
      value: String(rows),
      label: rows.toLocaleString("en-US"),
      title: `Keep ${rows.toLocaleString("en-US")} rows of history`,
    }));
</script>

<div class="flex flex-col gap-4">
  <!-- One row per card, all from one lazily loaded chunk, so a search and a pill each land on the card they name. -->
  <div data-setting="terminal-dock" hidden={!shown("terminal-dock")}>
    {#if active}
      <LazyMount load={loadTerminalSection} name="Terminal settings" props={{ part: "dock" }} />
    {/if}
  </div>
  <div data-setting="terminal-type" hidden={!shown("terminal-type")}>
    {#if active}
      <LazyMount load={loadTerminalSection} name="Terminal settings" props={{ part: "type" }} />
    {/if}
  </div>
  <div data-setting="terminal-input" hidden={!shown("terminal-input")}>
    {#if active}
      <LazyMount load={loadTerminalSection} name="Terminal settings" props={{ part: "input" }} />
    {/if}
  </div>

  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any([
      "terminal-screen-reader",
      "terminal-gpu",
      "terminal-option-as-meta",
      "terminal-smooth-wheel",
      "terminal-copy-on-select",
      "terminal-agent-composer",
      "terminal-scrollback",
    ])}
    data-group="terminal-rendering"
  >
    <h3 class="gp-label">Terminal behavior &amp; rendering</h3>
    <div data-setting="terminal-screen-reader" hidden={!shown("terminal-screen-reader")}>
      <SettingToggle
        label="Terminal screen reader support"
        description="Builds an accessible row-by-row tree of the terminal grid and announces new output. Without it the terminal is a picture of text to assistive technology."
        ariaLabel="Terminal screen reader support"
        checked={prefs.terminalScreenReader}
        onchange={(next) => interfaceStore.setTerminalScreenReader(next)}
      />
      <p class="text-micro text-textMuted">
        Off by default because the tree is rebuilt as output arrives, which costs time on a session that prints
        continuously. It does not make the shell's input line an editable field: text-expansion tools that rewrite
        the focused field still cannot act inside a terminal.
      </p>
    </div>

    <div data-setting="terminal-gpu" hidden={!shown("terminal-gpu")}>
      <SettingToggle
        label="GPU terminal rendering"
        description="Draws the terminals you can see with WebGL instead of page elements, which keeps a continuously redrawing agent off the interface's main thread."
        ariaLabel="GPU terminal rendering"
        checked={prefs.terminalGpu}
        onchange={(next) => interfaceStore.setTerminalGpu(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Turn it off if terminal text draws wrongly on your graphics hardware. A terminal whose GPU
        context is lost goes back to the ordinary renderer for the rest of its life on its own.
      </p>
    </div>

    <div data-setting="terminal-option-as-meta" hidden={!shown("terminal-option-as-meta")}>
      <SettingToggle
        label="Option as Meta in terminals"
        description="Option+B and Option+F move by word and Option+key reaches shell and agent shortcuts, instead of typing a symbol."
        ariaLabel="Option as Meta in terminals"
        checked={prefs.terminalOptionAsMeta}
        onchange={(next) => interfaceStore.setTerminalOptionAsMeta(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Turn it off if your keyboard layout types a character with Option, such as @ on a German
        layout: with it on, that character cannot be typed inside a terminal. Option-click still selects text in
        programs that capture the mouse. Applies to open terminals at once.
      </p>
    </div>

    <div data-setting="terminal-smooth-wheel" hidden={!shown("terminal-smooth-wheel")}>
      <SettingToggle
        label="Smooth mouse-wheel scrolling in terminals"
        description="A mouse-wheel notch glides over a moment instead of jumping several rows."
        ariaLabel="Smooth mouse-wheel scrolling in terminals"
        checked={prefs.terminalSmoothWheel}
        onchange={(next) => interfaceStore.setTerminalSmoothWheel(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. A trackpad always scrolls directly, and a system setting for reduced motion turns the glide
        off whatever this says. Applies to open terminals at once.
      </p>
    </div>

    <div data-setting="terminal-copy-on-select" hidden={!shown("terminal-copy-on-select")}>
      <SettingToggle
        label="Select to copy in terminals"
        description="Selecting text in a terminal copies it to your clipboard on mouse release, stripping trailing padding."
        ariaLabel="Select to copy in terminals"
        checked={prefs.terminalCopyOnSelect}
        onchange={(next) => interfaceStore.setTerminalCopyOnSelect(next)}
      />
      <p class="text-micro text-textMuted">
        On by default. Applies to open terminals at once. You can also toggle it per pane from the terminal context
        menu or tab options.
      </p>
    </div>

    <div data-setting="terminal-agent-composer" hidden={!shown("terminal-agent-composer")}>
      <SettingToggle
        label="Prompt box under agent terminals"
        description="Adds a text field under Claude, Codex and other agent sessions. Return sends what you wrote to the agent, as if you had typed it."
        ariaLabel="Prompt box under agent terminals"
        checked={prefs.terminalAgentComposer}
        onchange={(next) => interfaceStore.setTerminalAgentComposer(next)}
      />
      <p class="text-micro text-textMuted">
        Off by default. A terminal's input line is not a text field, so dictation, proofreading and other tools that
        edit the focused field cannot work inside it; they work in this box. Applies to open sessions at once, and
        can be toggled from the tab options of an agent tab.
      </p>
    </div>

    <div data-setting="terminal-scrollback" hidden={!shown("terminal-scrollback")} class="flex flex-col gap-1.5">
      <div class="text-meta text-textMuted">Terminal scrollback: shells (rows)</div>
      <SettingSegment
        ariaLabel="Shell terminal scrollback rows"
        options={TERMINAL_SCROLLBACK_OPTIONS}
        value={String(prefs.terminalScrollback)}
        onselect={(rows) => interfaceStore.setTerminalScrollback(Number(rows))}
      />
      <div class="text-meta text-textMuted">Terminal scrollback: agents and task runs (rows)</div>
      <SettingSegment
        ariaLabel="Agent terminal scrollback rows"
        options={TERMINAL_SCROLLBACK_OPTIONS}
        value={String(prefs.terminalAgentScrollback)}
        onselect={(rows) => interfaceStore.setTerminalAgentScrollback(Number(rows))}
      />
      <p class="text-micro text-textMuted">
        Rows of history each terminal keeps. Every terminal holds about twelve bytes per column per row whether or
        not the row has text (roughly 12 MB for 5,000 rows at 200 columns), and the terminals of every repository
        tab you have visited stay open, so agents default to 4,000. Lowering a value trims open terminals at once.
      </p>
    </div>
  </section>

  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["keybindings-editor"])}>
    <div data-setting="keybindings-editor" hidden={!shown("keybindings-editor")}>
      <KeybindingsSettings mode="editor" />
    </div>
  </section>
</div>
