<script lang="ts">
  import SettingsModal from "@waylode/ui/components/SettingsModal.svelte";
  // App mounts this once; panels that confirm through askConfirm render nothing without it.
  import PromptModal from "@waylode/ui/components/PromptModal.svelte";

  let isOpen = $state(true);
  // Exposed so the probe can drive the closed -> open transition, which is
  // the only thing that can prove the on-open re-read actually re-runs.
  (globalThis as Record<string, unknown>).__gpSetOpen = (next: boolean) => (isOpen = next);
</script>

<SettingsModal {isOpen} onClose={() => (isOpen = false)} />
<PromptModal />
