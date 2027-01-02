<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import TerminalSession from "./TerminalSession.svelte";
  import {
    resolveStage1BenchLauncher,
    type Stage1BenchLauncher,
  } from "../terminal/stage1Bench";

  /**
   * Gated Stage 1 A/B single-pane Tauri xterm.js host.
   *
   * Mounted ONLY when `src/main.ts` detects `?stage1BenchSession=<id>` from
   * `WAYLODE_STAGE1_BENCH_SESSION`. Attaches directly to the pre-spawned
   * `waylode-ptyd` session through the real shipping `TerminalSession.svelte`
   * (WebglAddon, OSC 7700 `frameProbe.ts`, `cmd_terminal_attach`, and
   * post-`term.write` `cmd_terminal_ack` backpressure) and stays alive after
   * session exit so the benchmark harness can sample process telemetry before
   * terminating the window cleanly.
   *
   * Uses an agent launcher (`"codex"`) by default so `terminalScrollbackFor`
   * allocates 4,000 scrollback rows matching `waylode-gpui-term --agent`, and
   * switches to `"shell"` (10,000 rows) when `--no-agent` is selected.
   */
  let {
    sessionId,
    launcher,
  }: {
    sessionId: string;
    launcher?: Stage1BenchLauncher;
  } = $props();

  const resolvedLauncher = $derived(
    launcher ??
      resolveStage1BenchLauncher(
        sessionId,
        typeof window !== "undefined" ? window.location.search : "",
      ),
  );
</script>

<main
  class="stage1-bench-pane"
  data-stage1-bench-session={sessionId}
  data-stage1-bench-launcher={resolvedLauncher}
>
  <TerminalSession
    repoPath=""
    tabId="stage1-bench"
    launcher={resolvedLauncher}
    attachSessionId={sessionId}
    active={true}
    onscreen={true}
    onTitle={() => {}}
    onChord={() => false}
  />
</main>

<style>
  .stage1-bench-pane {
    position: fixed;
    inset: 0;
    width: 100vw;
    height: 100vh;
    margin: 0;
    padding: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    background: var(--bg-main);
  }
</style>
