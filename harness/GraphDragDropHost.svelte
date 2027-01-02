<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount } from "svelte";
  import CommitTable from "../src/lib/components/CommitTable.svelte";
  import PromptModal from "../src/lib/components/PromptModal.svelte";
  import RebaseModal from "../src/lib/components/RebaseModal.svelte";

  let isRebaseOpen = $state(false);
  let rebaseInitialOnto = $state<string | null>(null);

  onMount(() => {
    const onRebase = (event: Event) => {
      const candidate =
        event instanceof CustomEvent
          ? (event.detail as { initialOnto?: unknown } | null)?.initialOnto
          : null;
      rebaseInitialOnto =
        typeof candidate === "string" && candidate.trim() ? candidate.trim() : null;
      isRebaseOpen = true;
    };
    window.addEventListener("gitpulse:rebase", onRebase);
    return () => {
      window.removeEventListener("gitpulse:rebase", onRebase);
    };
  });
</script>

<div class="flex h-full w-full flex-col bg-background text-textPrimary">
  <CommitTable />
</div>

<PromptModal />
<RebaseModal
  isOpen={isRebaseOpen}
  initialOnto={rebaseInitialOnto}
  onClose={() => {
    isRebaseOpen = false;
    rebaseInitialOnto = null;
  }}
/>
