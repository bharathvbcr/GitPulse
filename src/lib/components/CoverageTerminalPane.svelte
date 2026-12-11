<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import {
    Check,
    ChevronDown,
    ChevronRight,
    Clipboard,
    ExternalLink,
    LoaderCircle,
    Square,
    Terminal,
    X,
  } from "@lucide/svelte";
  import { Terminal as XTerm } from "@xterm/xterm";
  import "@xterm/xterm/css/xterm.css";
  import { copyText } from "../desktop/clipboard";
  import { proposeGrid } from "../terminal/splitChildGrid";
  import {
    buildTermTheme,
    isTranslucentHexColor,
    sameTheme,
    shouldRefit,
  } from "./TerminalSession.svelte";

  export type CoverageTerminalStatus =
    | "running"
    | "stopping"
    | "handed_off"
    | "passed"
    | "failed"
    | "stopped"
    | "timed_out";

  let {
    command,
    status,
    notice = null,
    diagnosticsText = "",
    collapsed = $bindable(false),
    onStop,
    onOpenInConsole,
    onResize,
    onDismiss,
  }: {
    command: string;
    status: CoverageTerminalStatus;
    notice?: string | null;
    diagnosticsText?: string;
    collapsed?: boolean;
    onStop?: () => void;
    onOpenInConsole?: () => void;
    onResize?: (rows: number, cols: number) => void;
    onDismiss?: () => void;
  } = $props();

  let hostEl = $state<HTMLDivElement | null>(null);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let term: XTerm | null = null;
  let resizeObserver: ResizeObserver | null = null;
  let lastTheme: Record<string, string> | null = null;
  let currentDims: { rows: number; cols: number } | null = null;
  let pendingChunks: Uint8Array[] = [];
  let mounted = false;

  const isRunning = $derived(status === "running" || status === "stopping");
  const canStop = $derived(status === "running" && Boolean(onStop));
  const canOpenInConsole = $derived(status === "running" && Boolean(onOpenInConsole));

  function readCssTheme(): Record<string, string> {
    const styles = getComputedStyle(document.documentElement);
    return buildTermTheme((name, fallback) => styles.getPropertyValue(name).trim() || fallback);
  }

  function applyTheme() {
    if (!term) return;
    const next = readCssTheme();
    if (!sameTheme(lastTheme, next)) {
      term.options.allowTransparency = isTranslucentHexColor(next.background);
      term.options.theme = next;
      lastTheme = next;
    }
  }

  function fitNow() {
    if (!term || !hostEl || collapsed) return;
    const rect = hostEl.getBoundingClientRect();
    const rendered = rect.width > 0 && rect.height > 0;
    const proposed = rendered ? proposeGrid(term) : undefined;
    if (!shouldRefit(currentDims, proposed, rendered) || !proposed) return;
    term.resize(proposed.cols, proposed.rows);
    currentDims = { rows: term.rows, cols: term.cols };
    onResize?.(term.rows, term.cols);
  }

  function flushPending() {
    if (!term || pendingChunks.length === 0) return;
    const queued = pendingChunks;
    pendingChunks = [];
    for (const chunk of queued) {
      term.write(chunk);
    }
  }

  function mountTerminal() {
    if (!hostEl || term) return;
    const theme = readCssTheme();
    lastTheme = theme;
    const instance = new XTerm({
      convertEol: false,
      cursorBlink: false,
      disableStdin: true,
      scrollback: 5000,
      fontSize: 12,
      fontFamily: "var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace)",
      allowTransparency: isTranslucentHexColor(theme.background),
      theme,
    });
    instance.open(hostEl);
    term = instance;
    flushPending();
    fitNow();

    resizeObserver = new ResizeObserver(() => {
      applyTheme();
      fitNow();
    });
    resizeObserver.observe(hostEl);
  }

  /** Appends raw ANSI bytes from the live coverage PTY stream. */
  export function writeBytes(bytes: Uint8Array) {
    if (bytes.byteLength === 0) return;
    if (term) {
      term.write(bytes);
    } else {
      // Bound pre-mount buffer to avoid unbounded growth if collapsed before mount.
      if (pendingChunks.length >= 256) pendingChunks.shift();
      pendingChunks.push(bytes.slice());
    }
  }

  /** Clears the terminal buffer for a new coverage command run. */
  export function reset() {
    pendingChunks = [];
    term?.reset();
  }

  async function copyDiagnostics() {
    const text = diagnosticsText.trim();
    if (!text) return;
    const ok = await copyText(text);
    if (!ok) return;
    copied = true;
    if (copyTimer !== null) window.clearTimeout(copyTimer);
    copyTimer = window.setTimeout(() => {
      copied = false;
      copyTimer = null;
    }, 1800);
  }

  onMount(() => {
    mounted = true;
    if (!collapsed && hostEl) mountTerminal();
  });

  $effect(() => {
    if (!mounted) return;
    if (!collapsed && hostEl) {
      if (!term) {
        mountTerminal();
      } else {
        requestAnimationFrame(() => {
          applyTheme();
          fitNow();
        });
      }
    }
  });

  onDestroy(() => {
    mounted = false;
    if (copyTimer !== null) window.clearTimeout(copyTimer);
    resizeObserver?.disconnect();
    resizeObserver = null;
    term?.dispose();
    term = null;
    pendingChunks = [];
  });
</script>

<section
  data-coverage-terminal-pane
  aria-label="Live coverage terminal output"
  class="shrink-0 bg-surface/40 font-sans"
>
  <div class="flex flex-wrap items-center gap-2 px-4 py-1.5">
    <button
      type="button"
      class="gp-icon-btn"
      data-size="sm"
      aria-expanded={!collapsed}
      aria-label={collapsed ? "Expand live coverage terminal" : "Collapse live coverage terminal"}
      title={collapsed ? "Expand live coverage terminal" : "Collapse live coverage terminal"}
      onclick={() => (collapsed = !collapsed)}
    >
      {#if collapsed}
        <ChevronRight size={12} />
      {:else}
        <ChevronDown size={12} />
      {/if}
    </button>
    <Terminal size={12} class="shrink-0 text-textMuted" />
    <span class="text-micro font-medium text-textPrimary shrink-0">Coverage PTY</span>
    {#if status === "running"}
      <span class="inline-flex items-center gap-1 text-micro text-accent shrink-0">
        <LoaderCircle size={10} class="animate-spin" />
        Running
      </span>
    {:else if status === "stopping"}
      <span class="inline-flex items-center gap-1 text-micro text-warn shrink-0">
        <LoaderCircle size={10} class="animate-spin" />
        Stopping…
      </span>
    {:else if status === "handed_off"}
      <span class="text-micro text-accent shrink-0">Open in Console</span>
    {:else if status === "passed"}
      <span class="text-micro text-ok shrink-0">Passed</span>
    {:else if status === "timed_out"}
      <span class="text-micro text-danger shrink-0">Timed out</span>
    {:else if status === "stopped"}
      <span class="text-micro text-warn shrink-0">Stopped</span>
    {:else}
      <span class="text-micro text-danger shrink-0">Failed</span>
    {/if}
    <code
      class="min-w-0 flex-1 truncate font-mono text-micro text-textMuted"
      title={command}
    >{command}</code>
    <div class="flex items-center gap-1.5 shrink-0">
      {#if canStop}
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          data-coverage-pty-stop
          title="Stop the running coverage command and reap its process group"
          onclick={onStop}
        >
          <Square size={10} />
          Stop
        </button>
      {/if}
      {#if canOpenInConsole}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-coverage-pty-console
          title="Hand off this live coverage session to the dock Console without interrupting it"
          onclick={onOpenInConsole}
        >
          <ExternalLink size={10} />
          Open in Console
        </button>
      {/if}
      {#if diagnosticsText.trim()}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-coverage-pty-copy
          title="Copy captured coverage output diagnostics"
          onclick={() => void copyDiagnostics()}
        >
          {#if copied}
            <Check size={10} class="text-ok" />
            <span class="text-ok">Copied</span>
          {:else}
            <Clipboard size={10} />
            <span>Copy diagnostics</span>
          {/if}
        </button>
      {/if}
      {#if !isRunning && onDismiss}
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Hide coverage terminal"
          title="Hide coverage terminal"
          onclick={onDismiss}
        >
          <X size={12} />
        </button>
      {/if}
    </div>
  </div>
  {#if notice}
    <div class="px-4 pb-1 text-micro text-warn">{notice}</div>
  {/if}
  <div
    bind:this={hostEl}
    data-coverage-terminal-viewport
    class="h-52 w-full overflow-hidden bg-terminal px-2 py-1"
    class:hidden={collapsed}
  ></div>
</section>
