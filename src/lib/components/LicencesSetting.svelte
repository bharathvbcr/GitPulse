<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** The notices of the projects Waylode is built from, as the licences ask: read when opened. */
  let text = $state<string | null>(null);
  async function load() {
    if (text !== null) return;
    const [notice, terminal] = await Promise.all([
      import("../../../NOTICE?raw"),
      import("../../../crates/waylode-term/vt/PROVENANCE.md?raw"),
    ]);
    text = `${notice.default.trimEnd()}\n\n${"-".repeat(64)}\n\n${terminal.default.trimEnd()}\n`;
  }
</script>

<details ontoggle={(event) => { if (event.currentTarget.open) void load(); }}>
  <summary class="cursor-pointer text-textPrimary text-meta font-medium">Open-source licences</summary>
  {#if text !== null}
    <pre data-licences class="mt-2 max-h-80 overflow-auto whitespace-pre-wrap select-text font-mono text-micro text-textMuted">{text}</pre>
  {/if}
</details>
