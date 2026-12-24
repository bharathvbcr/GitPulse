<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * A terminal file pane whose file its host chooses, as TerminalPanel does for
   * a file tab: the pane asks through `onSelectFile`, and each choice comes back
   * as a new file, line and reveal number.
   */
  import { untrack } from "svelte";
  import TerminalFilePane from "../src/lib/components/TerminalFilePane.svelte";

  let { repoPath, first, explorer = false, onChoose }: {
    repoPath: string;
    first: string;
    explorer?: boolean;
    onChoose?: (path: string, line: number | null) => void;
  } = $props();

  let shown = $state(untrack(() => ({ path: first, line: null as number | null, column: null as number | null, seq: 0 })));
</script>

<TerminalFilePane
  tabId="pane-host"
  {repoPath}
  filePath={shown.path}
  revealLine={shown.line}
  revealColumn={shown.column}
  revealSeq={shown.seq}
  defaultExplorerOpen={explorer}
  onscreen={true}
  onSelectFile={(path, line, column) => {
    onChoose?.(path, line ?? null);
    shown = { path, line: line ?? null, column: column ?? null, seq: shown.seq + 1 };
  }}
/>
