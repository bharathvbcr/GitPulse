<script lang="ts">
  import LazyMount from "./LazyMount.svelte";
  import { loadLanguageLogo } from "./lazyLoaders";

  let {
    filePath = "",
    size = 14,
    class: className = "",
  }: {
    filePath?: string;
    size?: number;
    class?: string;
  } = $props();
</script>

<LazyMount load={loadLanguageLogo} name="Language logo" props={{ filePath, size, class: className }} />
