<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Accessible command input bar paired with `xterm.js` under a plain shell
   * when screen reader mode is active (`terminal/commandBar.ts`).
   *
   * `xterm.js` keeps its helper textarea empty by design, so assistive
   * technology and text-expansion tools cannot review or edit the current
   * shell input line inside the grid. This bar provides a real `<input>`
   * control with local command history, plus a direct-input bypass so
   * full-screen interactive programs (editors, pagers, TUIs) continue to
   * receive raw keystrokes in `xterm.js`.
   */
  import CornerDownLeft from "@lucide/svelte/icons/corner-down-left";
  import Keyboard from "@lucide/svelte/icons/keyboard";
  import { composerKeyAction } from "../terminal/agentComposer";
  import { rememberCommand } from "../terminal/commandBar";

  let {
    disabled = false,
    hold = null,
    onSubmit,
    onFocusTerminal,
  }: {
    /** True while the session is spawning or has exited. */
    disabled?: boolean;
    /** Why Run waits (`commandBarHold`). The text stays editable; only sending is held. */
    hold?: string | null;
    /** Sends the composed command + Return to the live PTY. */
    onSubmit: (command: string) => boolean | void;
    /** Hands focus directly to the underlying xterm.js terminal. */
    onFocusTerminal?: () => void;
  } = $props();

  const hintId = `accessible-term-hint-${Math.random().toString(36).slice(2, 9)}`;

  let command = $state("");
  let directMode = $state(false);
  let history = $state<string[]>([]);
  let historyIndex = $state(-1);
  let savedDraft = $state("");
  let inputEl: HTMLInputElement | undefined = $state();

  export function focusInput(): void {
    directMode = false;
    inputEl?.focus();
  }

  function submit(): void {
    if (disabled || hold) return;
    const text = command;
    const ok = onSubmit(text);
    if (ok === false) return;
    history = rememberCommand(history, text);
    historyIndex = -1;
    savedDraft = "";
    command = "";
  }

  function enterDirectMode(): void {
    directMode = true;
    onFocusTerminal?.();
  }

  function leaveDirectMode(): void {
    directMode = false;
    queueMicrotask(() => inputEl?.focus());
  }

  function handleKeydown(event: KeyboardEvent): void {
    // An input method that is composing owns every key, arrows included.
    if (event.isComposing || event.keyCode === 229) return;
    const action = composerKeyAction(event);
    if (action === "send") {
      event.preventDefault();
      submit();
      return;
    }
    if (action === "leave") {
      event.preventDefault();
      onFocusTerminal?.();
      return;
    }
    if (event.key === "ArrowUp" && history.length > 0) {
      event.preventDefault();
      if (historyIndex === -1) {
        savedDraft = command;
        historyIndex = history.length - 1;
      } else if (historyIndex > 0) {
        historyIndex -= 1;
      }
      command = history[historyIndex] ?? "";
      return;
    }
    if (event.key === "ArrowDown" && historyIndex !== -1) {
      event.preventDefault();
      if (historyIndex < history.length - 1) {
        historyIndex += 1;
        command = history[historyIndex] ?? "";
      } else {
        historyIndex = -1;
        command = savedDraft;
      }
    }
  }
</script>

<div
  class="shrink-0 px-2 pb-1.5 flex items-center gap-1.5"
  role="region"
  aria-label="Accessible terminal command input"
  data-testid="accessible-terminal-bar"
  data-direct-mode={directMode ? "true" : "false"}
>
  {#if directMode}
    <span class="text-micro text-textMuted flex-1 min-w-0 truncate">
      Direct terminal input active — keystrokes go straight to the terminal.
    </span>
    <button
      type="button"
      class="gp-btn shrink-0 flex items-center gap-1"
      data-size="sm"
      data-variant="ghost"
      data-testid="accessible-terminal-direct-toggle"
      aria-pressed="true"
      onclick={leaveDirectMode}
    >
      <Keyboard size={12} aria-hidden="true" />
      <span>Use command input</span>
    </button>
  {:else}
    <input
      bind:this={inputEl}
      bind:value={command}
      type="text"
      class="gp-field flex-1 min-w-0 font-mono text-xs"
      aria-label="Shell command input"
      aria-describedby={hintId}
      placeholder="Type a shell command… (Enter runs, Up/Down history, Escape focuses terminal)"
      autocomplete="off"
      spellcheck="false"
      {disabled}
      data-testid="accessible-terminal-input"
      onkeydown={handleKeydown}
    />
    <span id={hintId} class="sr-only">
      Type and edit a shell command. Press Enter to run, Up or Down for command history, or Escape to focus the terminal for direct keystrokes. Use direct input for passwords: what you type here is shown and can be recalled, unless the line starts with a space.
    </span>
    <button
      type="button"
      class="gp-btn shrink-0 flex items-center gap-1"
      data-size="sm"
      data-variant="primary"
      data-testid="accessible-terminal-run"
      title="Run command in terminal (Enter)"
      disabled={disabled || !!hold}
      onclick={submit}
    >
      <CornerDownLeft size={12} aria-hidden="true" />
      <span>Run</span>
    </button>
    <button
      type="button"
      class="gp-btn shrink-0 flex items-center gap-1"
      data-size="sm"
      data-variant="ghost"
      data-testid="accessible-terminal-direct-toggle"
      aria-pressed="false"
      title="Bypass command input and send raw keystrokes directly to the terminal (for editors and pagers)"
      onclick={enterDirectMode}
    >
      <Keyboard size={12} aria-hidden="true" />
      <span>Direct input</span>
    </button>
  {/if}
</div>
{#if hold && !directMode}
  <p class="shrink-0 px-2 pb-1.5 text-micro text-warn" role="status" data-testid="accessible-terminal-hold">{hold}</p>
{/if}
