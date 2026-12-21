<script lang="ts">
  import { X } from "lucide-svelte";
  let { label = "Save", children, ...restProps } = $props();
</script>

<button type="button" aria-label="Close modal" title="Close"><X size={14} /></button>
<button type="button" aria-labelledby="close-heading"><X size={14} /></button>
<button type="button"><X size={14} /><span>Close</span></button>
<button type="button">Save changes</button>
<button type="button">{label}</button>
<button type="button">{@render children()}</button>
<button type="button" {...restProps}><X size={14} /></button>
<button type="button"><img src="/icon.png" alt="Open menu" /></button>
