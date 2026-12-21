<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import TerminalSession from "./TerminalSession.svelte";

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
   */
  let {
    sessionId,
  }: {
    sessionId: string;
  } = $props();
</script>

<main class="stage1-bench-pane" data-stage1-bench-session={sessionId}>
  <TerminalSession
    repoPath=""
    tabId="stage1-bench"
    launcher="shell"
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
    background: var(--bg-canvas, #0d1117);
  }
</style>
